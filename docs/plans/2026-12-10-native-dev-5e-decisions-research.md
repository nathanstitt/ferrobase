# Part 5e (native dev mode): research and decision list

Date: 2026-12-10
Status: for the owner. No spec and no plan exist yet. The owner makes each decision below.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 8 ("Dev mode", "OTA"), section 11 ("Dev TLS"), section 12 (row 5e).

How to read the citations:

- `main:` is this worktree (`native-dev-5e`, equal to `origin/main` at `a74dff4c`).
- `5d:` is the worktree `ferrobase-5d` (branch `web-dev-5d`, head `58b7b391`, 73 commits ahead of `main`).
- `5c:` is `ferrobase-5c/docs/specs/2026-12-07-build-5c-ota-design.md`. `1c:` is `ferrobase-1c/docs/specs/2026-12-10-auth-1c-design.md`.
- `Q7:` is `spike/answers2/Q7-phones.md` on `main`.
- `nm:` is `ferrobase-5d/e2e-native/fixture/node_modules` (react-native 0.88.0, metro-runtime 0.87.3, react-refresh 0.14.2, one 2.24.0, vxrn 2.24.0).
- `tc:` is `/Users/nas/code/tinycld/tinycld` (read only).

Marks: **SECURITY**, **PLATFORM** (platform-specific), or none.

## 1. What exists now

### 1.1 The main design

- The v1 minimum of dev mode is file watch, incremental rebuild and full reload on web and native (`main:docs/specs/2026-11-30-ferrobase-design.md:405`).
- "Native dev mode is not proved at all. It needs debug binaries and the React Native dev-server protocol, and gets its own spike before a plan" (design:408). Spike 7 built no debug binary and recorded no endpoint (`main:spike/answers/Q7-fast-refresh.md`, "Not checked").
- Row 5e: "Native dev mode: dev server for phones, dev TLS, Fast Refresh on native", after 5b and 5d (design:594). Part 5b moved "native dev mode and uniwind's dev mode" to 5e (design:596).
- Development transport is plain HTTP on the local network; dev TLS with a private CA is an opt-in (design:456-459; decision of 2026-12-05, `Q7:26-30`).
- Dev TLS in section 11: a local CA made in Rust, `ferrobase dev trust`, a real phone installs the CA by hand, no tunnel (design:559-567). Sub-project 8 also lists "dev TLS" (design:584). The two rows overlap.
- Each app builds its own development binary. Ferrobase ships no dev client binary and does not call Xcode or Gradle (design:464, 470).

### 1.2 Native bundles (5b, on `main`)

- One Rolldown build: input `virtual:one-entry-native`, IIFE, no code splitting, target `es2020`, the prelude as `intro` (`main:crates/ferrobase-build/src/native/mod.rs:722-750`).
- Block scoping is lowered on the final chunk in `render_chunk`, always (`native/mod.rs:464-465`). Reason: Hermes gives a loop one binding (`native/mod.rs:10-11`).
- The values are production values: `__DEV__` is `false` (`main:crates/ferrobase-build/src/env.rs:320`, `native/prelude.js:10`); `NODE_ENV` is `production` (`env.rs:296`).
- Routes are `() => import("./app/<file>")` in one chunk; no route is fetched (`native/entry.rs:15-26`).
- No source map option exists for a native build (`native/mod.rs:722-750`; design:427).
- Transforms that dev mode must keep: codegen, Flow strip, worklets, lowering (`native/swc.rs:203,270,361,488`), auto-worklet sites before React Compiler (`native/worklet_sites.rs:60`), assets (`native/assets.rs:353`), uniwind's native style module (design:398).
- `build-native` has no dev flag and no watch (`main:crates/ferrobase/src/build_native_command.rs:27-50`).
- The Hermes step is about 3.4 s against 0.4 s for the JavaScript (design:414).
- The e2e runner is local. It uses RELEASE binaries only (`main:e2e-native/build-binaries.sh:121-128,150`); no debug binary exists. A binary build takes about 7 min (iOS) and 9 min (Android) and 18 GB (`build-binaries.sh:18,41`).
- `e2e-native/run.sh` has no lock of a device. Its only fixed resource is `e2e-native/out/run-<platform>` (`run.sh:62`).
- The fixture's Android network config permits clear text only to `10.0.2.2` and `localhost` (`main:e2e-native/fixture/e2e-network/network_security_config.xml:15-18`). A LAN address is refused.
- `serve` listens on `127.0.0.1` only (`main:crates/ferrobase/src/lib.rs:381-383`). The sync upgrade lets a request with no `Origin` in; an `Origin` must be local or in `--allow-origin` (`main:crates/ferrobase-sync/src/server.rs:822-826,850-853,913-914`). React Native on Android sends an `Origin` on its WebSocket, so the runner needs `--allow-origin http://10.0.2.2:<port>` (`run.sh:190-193`).

### 1.3 Web dev mode (5d, branch `web-dev-5d`)

State: Part A (facts U1 to U10) and stage 1 up to Task 25 are committed. Stage 2 (Tasks 27 to 31, React Fast Refresh) is NOT built: `runtime.js` has no `applyJs` and no `performReactRefresh` (`5d:crates/ferrobase-build/src/dev/runtime.js`, 124 lines; plan `5d:docs/plans/2026-12-07-build-5d-web-dev.md:1490-1608`). The six `Owner` decisions of the 5d spec (D16, D27 to D31) are assumed, not answered (plan:13-24).

What 5e can use:

- `DevSession`: one loop, the change source, the merge, the classes, the event stream, the backend procedure (`5d:crates/ferrobase/src/dev/session.rs:286,429,545,615`; spec section 6).
- `DevWeb`, the engine wrapper over `rolldown_dev::DevEngine` 1.3.2: `start`, `change`, `full_build`, `lazy`, `register_client`, `delivered` (`5d:crates/ferrobase-build/src/dev.rs:288,364,382,393,416,437,443`). `Build::WebDev` (`5d:crates/ferrobase-build/src/react_compiler.rs:807`).
- The dev socket and its frames (`5d:crates/ferrobase/src/dev/frames.rs:20,47`; `clients.rs:262`); `DevSite` in memory (`site.rs:47,187`); the watcher (`watcher.rs`).
- The guard: a local `Host` with the listener's port, `Sec-Fetch-Site`, own `Origin`; a request with none of the three headers passes (`5d:crates/ferrobase/src/dev/guard.rs:17-45`). The listener is `127.0.0.1` (`5d:crates/ferrobase/src/dev/mod.rs:130`).
- The runtime part of the dev client uses no `window` and no `document`: "Part 5e gives the runtime another shell" (`runtime.js:3-5`; spec section 13).
- The 5d spec, section 19, lists what 5e gets: a second engine in the session, the socket protocol with a `platform` in `hello`, the Fast Refresh rules and the dev footer as they are, "not lazy on native", the security rules as lists. It ends: "Part 5e must find out by its own spike what a React Native debug binary asks of a dev server."
- Measured: a patch task of the 300-route app takes 39 ms (Mac); a session holds about 700 MB after 200 changes (facts U5, U8).

### 1.4 OTA (5c) and auth (1c): not on `main`

- 5c is not complete (Tasks 15 to 21 are open: `serve --native`, the client module). Updates are off in a debug binary, by One's own code (`5c:78`, `5c:295`, `5c:312`). A debug binary has its own fingerprint (`5c:138`). 5c leaves "a listener on a LAN address, dev TLS and the Android network config by build type" to 5e and sub-project 8 (`5c:33`, `5c:489`).
- The update client refuses `http:` except to `localhost`, a `.local` name or a private address (`5c:341`).
- 1c removes `--insecure-dev-auth`, `--dev-user` and `dev_users.rs` (`1c:60`, `1c:985`). `serve` needs `--public-url`; it is the token claim `iss` (`1c:56`, `1c:179-180`).
- A request with no `Origin` is "a native app or a script": the refresh token is in the body, and the app keeps it in the OS key store, one key for each server URL (`1c:188`, `1c:898`).
- A browser sign-in on plain HTTP to an address that is not loopback is refused: "Web development on a LAN address needs dev TLS" (`1c:59`). 1c does not say what a native sign-in over plain HTTP on a LAN gets. 1c says nothing about `ferrobase dev`.

### 1.5 What a React Native debug binary asks of a dev server

Sources: React Native 0.88.0, metro-runtime 0.87.3 and vxrn 2.24.0, read in `nm:`.

- **Find the server.** iOS: the user default `RCT_jsLocation`, else `ip.txt` in the app, else `localhost`; port `RCT_METRO_PORT` (8081), fixed when the binary is built (`nm:react-native/React/Base/RCTBundleURLProvider.mm:20,207-222,555`). Android: the preference `debug_http_host`, else `10.0.2.2` on the emulator, else `localhost` (which needs `adb reverse`); the port is the resource `react_native_dev_server_port` (`nm:react-native/ReactAndroid/src/main/java/com/facebook/react/modules/systeminfo/AndroidInfoHelpers.kt:21-24,91-100`).
- **Status.** `GET /status` must answer `packager-status:running`; else the binary uses its embedded bundle (`RCTBundleURLProvider.mm:97-117`; `.../devsupport/PackagerStatusCheck.kt:81-82`).
- **Bundle.** `GET /<entry>.bundle?platform=<p>&dev=true&lazy=true&minify=false&…&app=<id>`, with `Accept: multipart/mixed` (`RCTBundleURLProvider.mm:468-487`; `.../devsupport/DevServerHelper.kt:284-299`). The content type must be JavaScript; a JSON body is an error message (`nm:react-native/React/Base/RCTJavaScriptLoader.mm:271-306`). `__DEV__` comes from the bundle, not from the binary.
- **Scheme.** iOS takes `https` from a user default. Android uses `https` only when the host text ends with `:443` (`.../devsupport/inspector/DevSupportHttpClient.kt:64,70`).
- **HMR.** React Native's own client opens `/hot` and speaks Metro's protocol (`register-entrypoints`, `update-start`, `update`, `update-done`, `error`); an unknown frame type is a red error screen (`nm:react-native/Libraries/Utilities/HMRClient.js:170-187,245-261`; `nm:metro-runtime/src/modules/HMRClient.js:39-65`). An update is Metro modules (`__d(factory, id, deps, …)`), run with `eval` (`metro-runtime/src/modules/HMRClient.js:5-15`).
- **Fast Refresh.** React Native calls `injectIntoGlobalHook(global)` itself (`nm:react-native/Libraries/Core/setUpReactRefresh.js:21-46`). The globals `$RefreshReg$`, `$RefreshSig$` and `module.hot` are a contract between Metro's transform and Metro's module system (`nm:metro-runtime/src/polyfills/require.js:270-281,345-359,405-530`), not with React Native.
- **Other paths.** `/message` (a socket; `{"version":2,"method":"reload"}` and `devMenu`), `/symbolicate` (POST; LogBox shows the raw stack when it fails), `/open-stack-frame`, `/inspector/device`, `/assets/<path>?platform=&hash=`. Only `/status` and the bundle are necessary to start.
- **Phone headers.** No `Origin` on HTTP requests. Android puts an `Origin` on a JS WebSocket (`.../modules/websocket/WebSocketModule.kt:150-151`).
- **Bytecode.** The loaders do not refuse bytecode from a URL. One's iOS debug build can ask for `&bytecode=hermes` (`nm:vxrn/src/exports/prebuildWithoutExpo.ts:3001`; `nm:vxrn/src/plugins/reactNativeDevServer.ts:634`). iOS only.

### 1.6 How One (vxrn 2.24.0) does native dev today

One already uses Rolldown's dev engine for native (`nm:vxrn/src/utils/createNativeDevEngine.ts:1012,1053-1060`). It is the nearest reference (MIT).

- It answers the stock requests: `/status`, each `*.bundle?platform=…` (with multipart progress parts), `/message`, `/symbolicate`, `/assets/*` (`nm:vxrn/src/plugins/reactNativeDevServer.ts:567-679,683-724,270-363,402-407`).
- The bundle is one file with no code splitting; all routes are in it (`createNativeDevEngine.ts:598-607,1707-1749`).
- It does NOT speak Metro's HMR protocol. It replaces React Native's `HMRClient` module with a module that does nothing, and the bundle opens its own socket with its own frames (`hmr:update` with the code, `hmr:reload`, `hmr:error`) (`createNativeDevEngine.ts:1927-1966,1121-1131,95-106`).
- Its runtime is the `implement` text over Rolldown's `DevRuntime`; it runs a patch with `globalEvalWithSourceUrl` or indirect `eval`, and calls `DevSettings.reload` after each failure (`createNativeDevEngine.ts:3082-3340`).
- Refresh: the entry imports `react-refresh/runtime` first and calls `injectIntoGlobalHook(globalThis)` before `react-native/setup-env` (`createNativeDevEngine.ts:1628-1646`).
- `rebuildStrategy: 'never'`: the whole bundle is made again only for a bundle request (`createNativeDevEngine.ts:1185-1242`).
- A new or removed route file is a full build and a reload.
- One.Updates is off in DEBUG (`nm:one/ios/Nitro/OneUpdatesLauncher.swift:114-117`); the debug binary uses `RCTBundleURLProvider`.
- Its inspector and debugger paths come from `@react-native/dev-middleware`, which is a Node program.

## 2. What TinyCld needs for native development

TinyCld today is Expo 58 with expo-router and Metro, not One (`tc:package.json:124,139`). The facts below say what its developers use now. They are the bar for 5e; they are not a port plan.

| Need | Evidence |
|---|---|
| One port for the app and the backend. A Node proxy on 7100 joins PocketBase (7101) and Expo (7102), with the HMR socket | `tc:scripts/dev.ts:1-4,22-27,611-612,647-674` |
| Loopback by default; the LAN is an opt-in for a real device | `tc:scripts/dev.ts:6-10,109-118` |
| Plain HTTP for each native target; TLS is an opt-in | `tc:scripts/dev.ts:12-20`; `tc:README.md:70-82` |
| The simulator scripts set the dev server port for the binary, and run `adb reverse` for the emulator | `tc:scripts/ios-simulator.sh:80-91`; `tc:scripts/android-simulator.sh:109-110,125-126` |
| The app's server address in dev: `10.0.2.2:7100` on the emulator, `localhost:7100` on the simulator; a real device has no automatic address | `tc:lib/app-config.ts:15-26,88` |
| A debug binary with the Expo dev client; the dev menu is in daily use (a Maestro flow waits for its "Reload" entry) | `tc:package.json:129`; `tc:app.json:45-50`; `/Users/nas/code/tinycld/utils/screenshots/flows/golden-path.yaml:52-55` |
| Fast Refresh with state kept (`@expo/metro-runtime` first in the entry) | `tc:index.js:52-54` |
| Routes are not lazy on native (`asyncRoutes.default: false`); but `import()` and `React.lazy` exist in screens, and a first load of a lazy chunk from Metro can stop for 15 to 45 s | `tc:app.json:13-16`; `/Users/nas/code/tinycld/mail/tinycld/mail/screens/_layout.tsx:21`; `/Users/nas/code/tinycld/utils/screenshots/HANDOFF-ios-capture.md:52-57` |
| Size: about 4,780 source files in 13 members; 199 route files. Metro needs an 8 GB heap for a cold bundle | workspace count; `tc:scripts/dev.ts:497-509` |
| uniwind with a `dark` theme; reanimated 4.7.1 with worklets 0.13.0 | `tc:metro.config.cjs:154-158`; `tc:package.json:181,187` |
| Linked workspace members that are watched; one module instance for each real path | `tc:metro.config.cjs:8-28,88-116` |
| OTA is off in dev (`__DEV__`), Sentry is off in dev | `tc:core/lib/use-app-updates.ts:62`; `tc:core/lib/sentry.ts:59-60` |
| Tokens in AsyncStorage, the same in dev and release | `tc:core/lib/auth-storage.ts:1,46` |
| No native e2e suite; Maestro is used for store screenshots only, against the dev client | `tc:scripts/ota-e2e/README.md:1-25`; `golden-path.yaml:30-60` |
| No dev-only API in app code (`DevSettings`, `LogBox.ignoreLogs`, `module.hot`: none) | search of `tc:` |

Conclusions:

1. The bar is: one command, one port, loopback by default, plain HTTP, simulator and emulator with no manual step, Fast Refresh with state kept, the stock dev menu, a red screen with a source position.
2. A cold bundle of an app of this size is the main cost. One chunk with all routes removes the 15 to 45 s stop, but the first build must be fast and must not need 8 GB.
3. A real device is the less common case, and it is opt-in in TinyCld too.

## 3. The decision list

24 decisions in 7 groups, in dependency order. 5 have the mark SECURITY (D2, D3, D4, D5, F2).

### Group A: scope and method

#### A1. Which binary proves part 5e?

- **Options.**
  1. The debug binary of a One app (the e2e fixture), made by One's prebuild. Cost: a debug build of the fixture for each platform (about 16 min, one time). Risk: low.
  2. Also an Expo dev client binary (TinyCld's kind). Cost: the Expo manifest request and the launcher deep link (`nm:` has no Expo; vxrn serves a manifest at `reactNativeDevServer.ts:153-262`). Risk: a second protocol to keep.
  3. A dev client binary that Ferrobase ships. The design refused it (design:464).
- **Recommendation: 1.** The client framework is One (design:30), and TinyCld does not have to move (design:12).
- **Depends on it:** B2, D1, G1.
- **Mark:** none.

#### A2. Spike, stages and order

The design asks for a spike before a plan (design:408). Three inputs are not on `main`: 5d stage 2 (not built), 5c, 1c.

- **Options.**
  1. As 5d: the spec lists the unproved facts; Part A of the plan proves them with a stop gate; stage 1 is full reload on native; stage 2 is Fast Refresh. Cost: the spec can change after Part A.
  2. A separate spike (about 2 days, code that is discarded) before the spec. Cost: time; it follows the text of the design. Risk: lowest.
  3. One stage, no gate. Risk: high.
- **Recommendation: 1, with these facts first:** (N1) a debug binary of the fixture loads a plain JS bundle from `ferrobase` on the simulator and the emulator; (N2) a Rolldown dev build of the native entry with `dev_mode` runs on Hermes after the lowering step; (N3) a patch that is lowered and run with `eval` keeps the state of a component; (N4) the preamble runs before React Native's renderer; (N5) the time and memory of the first native dev build of the 300-route app; (N6) source maps through the SWC steps. Stage 2 of 5e starts only after 5d stage 2 is merged.
- **Depends on it:** each decision below that names a fact.
- **Mark:** none.

### Group B: how the phone gets its code

#### B1. Does the phone load the bundle from the dev server, or through the OTA path?

- **Options.**
  1. Metro-style: a debug binary asks the dev server for its bundle at each start and each reload. The binary's own dev support gives the dev menu, the red screen and LogBox.
  2. The OTA path: a release binary takes each build as an update. Cost: a manifest, a download and a restart for each change; the launcher patches; no Fast Refresh; `__DEV__` false, so no LogBox. Updates are off in a debug binary (`5c:78`), so this needs a release binary.
  3. Both.
- **Recommendation: 1.** Option 2 cannot give Fast Refresh, and it makes dev mode depend on 5c.
- **Depends on it:** all of groups B, C and E; F3.
- **Mark:** none.

#### B2. Which requests does the dev server answer, on which port, and what turns native on?

- **Options.**
  1. The stock paths on the one listener of `ferrobase dev`: `/status`, `/<any>.bundle?platform=`, `/assets/…`, `/message`, `/symbolicate`. A stock debug binary works with no native change, so no fingerprint change. A flag `--native <ios|android>` (repeatable) makes one native engine for each platform at start.
  2. Own paths under `/__ferrobase/dev/native/…`. This needs a change of each app's native code, thus a new fingerprint and a patch to keep.
  3. Stock paths, and the engine of a platform starts at the first bundle request. No flag; a hidden first build and hidden memory (about 0.4 to 0.7 GB for each engine, fact U8).
- **Recommendation: 1.** Port: `ferrobase dev` keeps its `--port`. The binary must have the same port (iOS `RCT_METRO_PORT` or `RCT_jsLocation`; Android the resource or `debug_http_host`). The README names each; D1 covers the simulator and the emulator. With `--native` and no `--port`, the default stays 8080 (one rule), and the fixture's debug binary is built for the port of its runner.
- **Cost:** multipart progress parts are necessary when a first build can be longer than the client's time limit. A `.bundle` request for a platform with no engine gets a JSON error that names the flag.
- **Depends on it:** D1, D3, E1, G1.
- **Mark:** PLATFORM.

#### B3. Bundle format in dev: plain JS or Hermes bytecode?

- **Options.**
  1. Plain JS, not minified, one IIFE chunk as 5b, development values (`__DEV__` true, `NODE_ENV` development, React's development builds), the lowering step kept. Cost: Hermes parses at start: about 0.5 s against 0.1 to 0.2 s in a small app (`Q7:19-22`); more in a large app.
  2. Bytecode for the first bundle, plain JS for patches. Cost: 3.4 s or more for each full bundle; the compiler must fit the Hermes of the debug binary; iOS only in One.
  3. Plain JS now, with bytecode as a later opt-in for a large app.
- **Recommendation: 3.** A patch is always plain JS, so the plain path must exist. Measure the start of the 300-route app in fact N5 before bytecode is planned.
- **Risk:** the lowering step runs over the whole chunk for each full bundle; its time for a large bundle is not measured (N5).
- **Depends on it:** B4, B6, C1.
- **Mark:** PLATFORM (bytecode would be iOS first).

#### B4. Source maps of native dev bundles

Native bundles have no map today.

- **Options.**
  1. Maps in dev only: Rolldown's map joined with the maps of codegen, Flow strip, worklets, React Compiler and the lowering step. Served by the dev server; the base of E2. Cost: medium to large; each SWC step must give a map.
  2. No map. LogBox shows positions in the bundle. Cost: none. A developer cannot find a line.
  3. Maps for production native bundles too. That is another part (5c says it is out, `5c:40`).
- **Recommendation: 1, with 2 as the recorded fallback of fact N6.** Stage 1 can ship with build errors that have positions (they come from the server, as in 5d section 14) while N6 is open.
- **Depends on it:** E2, E3.
- **Mark:** none.

#### B5. Lazy routes on native

- **Options.**
  1. Not lazy: each route is in the one chunk, as 5b and as One. The 5d spec assumes this (section 19). Cost: the first build reads the whole app; a new route file is a full build and a reload.
  2. Lazy compiles as on web: the shell gets a lazy chunk over HTTP and runs it with `eval`. Cost: a first visit waits for a rebuild (about 0.4 s for each route in the 300-route app, fact U3); a screen that waits on the network on a phone is the 15 to 45 s problem of TinyCld.
  3. Not lazy now; lazy as a later option when N5 shows a first build that is too slow.
- **Recommendation: 3.**
- **Risk:** how Rolldown's dev mode treats `import()` with no code splitting and `dev_mode.lazy` off is not proved (part of N2). `React.lazy` in app code must still work.
- **Depends on it:** B6, C2.
- **Mark:** none.

#### B6. When is the whole native bundle made again?

- **Options.**
  1. `RebuildStrategy::Always`, as web (5d D8): each change makes a patch and the whole bundle, with the lowering step. A reload is immediate, and the errors of the whole app are current. Cost: the full bundle work for each save.
  2. `Never`, as One: each change makes patches only; the whole bundle is made when a phone asks for it. Cost: a reload waits for one build; an error outside the changed module shows later.
  3. `Always` for the Rolldown part, and the lowering step only at a bundle request (the lowered text is cached by build number).
- **Recommendation: 3**, after N5 gives the numbers. It keeps the 5d rule "the output is current" and moves the one step that is slow.
- **Depends on it:** the `built` event of a native build, E1 (the time of a reload).
- **Mark:** none.

### Group C: hot updates

#### C1. The transport and the protocol of the HMR client

- **Options.**
  1. The 5d dev socket (`/__ferrobase/dev/ws`) with its frames, and a native shell in the bundle. React Native's `HMRClient` module is replaced by a module that does nothing (One's method). `hello` gets `platform` and the binary's fingerprint. A patch is a URL in the `update` frame; the shell gets it with `fetch` and runs it with `eval` and a source URL. Cost: one resolve rule; a native shell (about 200 to 300 lines of plain JS).
  2. Metro's `/hot` protocol, so that React Native's stock client works. Cost: patches in Metro's module form (`__d`, inverse dependencies) from a bundler that makes `registerFactory` patches: a second module system in the bundle. Risk: high; the boundary walk would be Metro's, not the rules of 5d section 11.
  3. Both.
- **Recommendation: 1.** One proved it with the same engine. One session, one frame set and one rule set for web and native.
- **Risk:** a later React Native can change the module path of `HMRClient`; a kept test must fail then. The iOS native red screen opens `/hot` itself (`nm:react-native/React/CoreModules/RCTRedBoxHMRClient.mm:31-48`); the server must answer that upgrade and send nothing.
- **Depends on it:** C2, C3, D3, E1.
- **Mark:** none.

#### C2. Fast Refresh on native, and React state kept

- **Options.**
  1. The rules of 5d section 11 with no change: the dev footer, the current-module value, the walk in the runtime, `performReactRefresh` once. A native preamble is the first import of the native entry: it imports `react-refresh/runtime`, calls `injectIntoGlobalHook(globalThis)` before `react-native` starts, and gives the runtime to the dev runtime. React Native's own `setUpReactRefresh` then finds the same hook.
  2. Use React Native's set-up only (`global.__ReactRefresh`), with no preamble. Risk: the order in a Rolldown chunk is not Metro's order.
  3. Stage 1 only (full reload) in 5e; Fast Refresh on native in a later part.
- **Recommendation: 1 in stage 2; 3 is the fallback if N3 or N4 fails.** The owner's answer to 5d D16 (a hook file runs its importers again) applies to native too.
- **Cost:** a patch must get the lowering step (a patch has `let` in loops too). The sync connection rule (5d D17) applies as it is.
- **Risk:** two copies of `react-refresh` (one from the app, one from `react-native`) give no refresh and no error.
- **Depends on it:** C3, G1.
- **Mark:** none.

#### C3. Styles in native dev (uniwind)

On native, the stylesheet is a JS module (uniwind's native style module), not a `link`. A developer adds Tailwind classes all the time, so this path decides if Fast Refresh is useful.

- **Options.**
  1. A style change makes the style module again, and each change of it is a reload. Cost: small. A new class in a component reloads the app: state is lost.
  2. The style module is a self-accepting module: its new text runs, uniwind's store gets the new styles, and one refresh draws them. Cost: a fact to prove (uniwind's native runtime takes a second registration; its Metro dev mode is the reference). An `update` then carries the style module before the component.
  3. Option 1 in stage 1, option 2 in stage 2.
- **Recommendation: 3.**
- **Depends on it:** the check for each uniwind release (design:401) gets a dev case.
- **Mark:** none.

### Group D: the network and security

#### D1. How the phone finds the server

| Target | Stock way | Needs |
|---|---|---|
| iOS simulator | `localhost:<port>` | The port in the binary, or the default `RCT_jsLocation` |
| Android emulator | `10.0.2.2:<port>`, or `localhost` after `adb reverse` | The port in the binary; a `Host` of `10.0.2.2` in the guard |
| Android phone on USB | `localhost` after `adb reverse tcp:<port> tcp:<port>` | No LAN listener |
| iOS phone on USB | None | The LAN path |
| A phone on the LAN | iOS: `ip.txt` or `RCT_jsLocation`; Android: "Change bundle location" in the dev menu (`debug_http_host`) | The LAN listener (D2), the guard (D3), the network config (D5) |

- **Options.**
  1. `ferrobase dev` runs no program (5d section 17, rule 9). It prints, in the `ready` event and the log, each address for each target and the exact commands (`adb reverse`, `xcrun simctl spawn booted defaults write <bundle id> RCT_jsLocation`). The developer or a script runs them.
  2. A second command, `ferrobase dev device`, runs `adb reverse` and `simctl` for running devices. `ferrobase dev` still runs no program.
  3. `ferrobase dev --native` runs them itself.
- **Recommendation: 2.** It keeps rule 9 for the server, and an agent gets one command with JSON output. No mDNS and no QR code in 5e.
- **Also:** in a debug bundle, `@ferrobase/client` takes the default server URL from the bundle's origin (`getDevServer()`), so the simulator, the emulator and a phone need no "connect to server" step. A deep link can still set another server.
- **Depends on it:** D2, D3, F2, G1.
- **Mark:** PLATFORM.

#### D2. The bind address

- **Options.**
  1. Loopback only, always. A real iPhone cannot be used. The simulator, the emulator and an Android phone on USB work.
  2. Loopback by default; `--lan <address>` adds one listener on one named address of the machine. Never `0.0.0.0`.
  3. `--host <address>` with any value, also `0.0.0.0`.
- **Recommendation: 2.** A named address makes the Host list exact, and the developer sees which network gets the server. It is the answer to 5d D28.
- **Depends on it:** D3, D4, D5, F2.
- **Mark:** SECURITY.

#### D3. The guard for phone requests

The dev server gives source text and source maps, and the sync path gives data. A phone sends no `Origin` and no `Sec-Fetch-Site`, so the 5d guard lets its requests in by the rule "a tool" (`guard.rs:11-12`). On loopback that is correct. On a LAN listener each device of the network is such a tool. A stock binary cannot carry a secret in its first requests: it builds `/status` and the bundle URL from a host and a port only.

- **Options.**
  1. No more checks on the LAN, as Metro and Expo. Each device of the network can read the source and open the sync socket.
  2. A list of peer addresses: `--lan` needs one or more `--device <IP>`; the LAN listener answers 403 to each other peer address. The Host list gets the LAN address (an IP literal) and, on loopback, `10.0.2.2`. The browser rules of 5d stay for each listener.
  3. Option 2, and a session secret in the bundle: the server writes a random value into each native bundle; the shell sends it in `hello` and in each payload request. The secret protects the dev socket and the patches, not the first bundle.
  4. A native change that adds a header to the binary's dev requests. A new fingerprint and one more patch.
- **Recommendation: 3.** The peer list is the only check that covers the first bundle of a stock binary. The secret costs little and stops a peer that takes the phone's address later.
- **Accepted risk to state in the spec:** on a hostile network, a device that takes the phone's IP address (ARP) reads the bundle. This is the class of risk that the owner accepted for plain HTTP (design:456).
- **Cost:** a phone whose DHCP address changes needs a new start with a new `--device`.
- **Depends on it:** F2, G1.
- **Mark:** SECURITY.

#### D4. Dev TLS on a LAN, the CA, and certificates that the phone trusts

Facts: plain HTTP on the LAN is the decided development transport (design:456). The row 5e and sub-project 8 both name dev TLS. A stock Android debug binary uses `https` for its bundle only on port 443; iOS needs a user default. A browser on a LAN address needs TLS to sign in after 1c (`1c:59`). On iOS a CA needs a profile and the full-trust switch; on Android a user CA and a binary that trusts user CAs (`Q7:71-72,96`).

- **Options.**
  1. No dev TLS in 5e. Phones use plain HTTP. Dev TLS moves to sub-project 8 whole.
  2. 5e builds the base: the CA and the server certificate in Rust (`rcgen`, `rustls`), `ferrobase dev --tls` (a second HTTPS listener beside HTTP), and `ferrobase dev trust` for the host, running simulators and running emulators. A debug binary still loads its bundle over HTTP; TLS is proved with a browser on the LAN and with the simulator. A real phone installs the CA by hand from a URL that the server prints.
  3. Option 2, and the bundle of a debug binary over TLS on both platforms (iOS default; Android needs port 443 or a native change).
- **Recommendation: 2.** It gives the row 5e its content, and 1c its LAN browser case. Option 3 fights the stock Android binary for little gain.
- **The CA (part of this decision):** one CA for each user of the machine (in the user's config directory, key file mode 0600), not for each data directory, so trust is given once. It is made on first use, has name constraints for private address ranges, `localhost` and `.local`, and is valid for a limited time (2 years; a server certificate 90 days). `ferrobase dev trust --remove` takes it out. The alternative is one CA for each data directory: a smaller damage if a key leaks, but a new trust step for each project.
- **Risk:** a CA key on a developer machine can sign for the names in its constraints for each device that trusts it. The name constraints and the README must say so.
- **Depends on it:** F2 (the web sign-in on a LAN), sub-project 8 (`test-server` uses the same code).
- **Mark:** SECURITY, PLATFORM.

#### D5. The native network config of a debug binary

A debug binary must reach `http://<LAN address>`. iOS: One's prebuild sets `NSAllowsLocalNetworking`; the app needs `NSLocalNetworkUsageDescription` (`Q7:35,43`). Android: clear text must be on for the debug build type and off for release; the overlay is proposed and not built, and the decision waits for a real Android phone (`Q7:47-48`; spike 2 summary, open item 1). The fixture permits only `10.0.2.2` and `localhost`.

- **Options.**
  1. 5e adds the debug overlay to the e2e fixture (`src/debug/res/xml/network_security_config.xml`: clear text on, user CAs trusted), keeps the release file, and documents both for apps. The debug fingerprint covers the debug file (`5c:138`).
  2. Option 1, and a check command (`ferrobase native check`) that reads the app's native project and reports a release build with clear text on, or a debug build with it off.
  3. Leave it to the app scaffold (`ferrobase new app`, sub-project 7).
- **Recommendation: 1 now; 2 moves to sub-project 7 with the scaffold.**
- **Risk:** a release binary built with the debug file ships with clear text on. The release fingerprint and the 5c import do not see it today.
- **Depends on it:** G1; the open item of spike 2.
- **Mark:** SECURITY, PLATFORM.

### Group E: what the developer sees

#### E1. The dev menu, reload, errors, and the phone's console

- **Options.**
  1. Stock parts only. The dev menu is the binary's (shake, Cmd+D, Cmd+M). A `reload` frame calls `DevSettings.reload()`. A build error goes to LogBox as a syntax-error entry that cannot be closed until `clear` or the next update; a `backend` error the same; a `schema` error as a warning. A failed build at start answers the bundle request with a JSON error, which the native red screen shows. The server answers `/message` and sends `reload` there too, for a bundle whose JS did not start. The shell sends `console` calls as a `log` frame (at most 64 KiB; the server writes them to stderr and to a `log` event).
  2. An own overlay as a React Native view in the bundle. Cost: UI code inside each app; it cannot show when the bundle did not start.
  3. Terminal only.
- **Recommendation: 1.** No UI code of Ferrobase runs in the app.
- **Risk:** LogBox's API for a build error (`LogBox.addException` with `isComponentError`/syntax-error fields) is internal and can change with React Native.
- **Depends on it:** G1 (a flow asserts the error text).
- **Mark:** none.

#### E2. Symbolication

- **Options.**
  1. `POST /symbolicate` in Rust: read the dev maps of the bundle and of each patch, map each frame, give the code frame from source text. Only files inside the app that are not hidden give source lines (the 5d rule for the overlay). `/open-stack-frame` and `/open-url` answer 404: the server starts no program.
  2. No endpoint. LogBox shows the raw stack (it fails soft).
  3. Option 1, and `/open-stack-frame` starts the editor of `$EDITOR`.
- **Recommendation: 1, when B4 has maps; else 2.**
- **Cost:** the request body is input from the phone: a size limit, and a frame names only a file that the session served.
- **Depends on it:** nothing.
- **Mark:** none.

#### E3. The debugger (React Native DevTools)

- **Options.**
  1. None in 5e. `/inspector/device`, `/json/list` and `/open-debugger` answer 404. "Open DevTools" in the dev menu does nothing.
  2. A port of the inspector proxy to Rust (a WebSocket relay between the device and a Chrome DevTools front end, with the front end's files). Cost: large; the front end is a big set of files to embed or to get.
  3. A document that says how to run `@react-native/dev-middleware` with Node beside `ferrobase dev`. It breaks "no Node".
- **Recommendation: 1.** State it in the README as a limit. Decide 2 after 5e, with use of the product as evidence.
- **Depends on it:** nothing.
- **Mark:** none.

### Group F: the backend, auth and updates

#### F1. The backend restart for phones

- **Options.**
  1. The 5d procedure with no change: the sync socket closes with 1012, the client resumes with deltas; another schema version sends `reload` to each client, also a phone. The dev addresses (`10.0.2.2`, the LAN address) are in the sync `Origin` list of `dev` by themselves, because React Native on Android sends an `Origin`.
  2. A phone always reloads after a backend restart.
- **Recommendation: 1.**
- **Risk to prove:** part 2c gives a phone a local store and an offline write queue. A phone that reloads after a schema change opens a local store of the old schema. The spec must say what the client does (2c's rule for a new schema version), and a test must cover it.
- **Depends on it:** G1.
- **Mark:** none.

#### F2. Auth tokens in dev

- **Options.**
  1. Before 1c is merged: `ferrobase dev` keeps `--insecure-dev-auth`, and refuses `--lan` together with it. After 1c: `ferrobase dev` uses real sign-in; its public URL is its loopback URL by default and `--public-url` gives another; a native sign-in (no `Origin`) over plain HTTP is accepted from loopback and from a `--device` address; test users come from `ferrobase auth create-user`.
  2. As 1, but `--lan` with `--insecure-dev-auth` is permitted for `--device` addresses.
  3. A dev sign-in that needs no password on loopback.
- **Recommendation: 1.** An unverified user id must never be reachable from a network.
- **Consequences to state:** the key store has one entry for each server URL (`1c:898`), so the same phone signs in again when the address changes. The token claim `iss` is the public URL, not the address that the phone used; 1c must say that the check does not compare `iss` with the request's host. A provider (OAuth) flow on a LAN address needs the redirect URI of the public URL, so it works only with `--public-url` and TLS.
- **Depends on it:** the order of 1c and 5e; D3; D4.
- **Mark:** SECURITY.

#### F3. Dev mode beside OTA, and the binary's fingerprint

- **Options.**
  1. `ferrobase dev` serves no `/ota/v1` path. A debug binary has updates off. A release binary that connects to a dev server keeps its embedded bundle and uses only sync. In `hello`, a phone sends its fingerprint; the server compares it with the debug fingerprint of the app and writes a warning ("build the debug binary again") to the log, to a `native` event and to the phone as a LogBox warning. It never refuses.
  2. As 1, but a fingerprint that differs is an error screen.
  3. `ferrobase dev` also serves OTA bundles, so a release binary follows each change. That is the test server's work (sub-project 8).
- **Recommendation: 1.** A JS-only change must not ask for a new binary; `ferrobase fingerprint --configuration debug` (`5c:138`) is not on `main` yet, so the check waits for 5c.
- **Depends on it:** the order of 5c and 5e.
- **Mark:** none.

### Group G: proof and scope

#### G1. Which tests prove it, with one run on a device at a time

Fact: `run.sh` has no lock (`main:e2e-native/run.sh`); two runs on one simulator would break each other.

- **Options.**
  1. Three layers. (a) Rust tests with no device: the stock endpoints (status, bundle, multipart, a JSON error), the guard tables with the new lists and peer addresses, symbolication, the session with a native engine through the channel source. (b) The native runtime and real patches in QuickJS, as 5d does for web (`tests/dev_runtime.rs`), plus the bundle run with the `hermes` VM on the host when the build script can make it (it proves the lowering step on Hermes with no device). (c) A local runner `e2e-native/run-dev.sh` with debug binaries of the fixture and Maestro: at most 8 flows for each platform; each flow waits for an `applied` event of the server, not for a time. Both runners take one lock for each device (a lock file with `flock` in `e2e-native/out/`), and refuse to start when it is held.
  2. Layer (c) only.
  3. Layers (a) and (b) only; a person checks devices by hand.
- **Recommendation: 1.** The device flows: (1) the app starts from the dev server; (2) a text change shows, and a counter keeps its value; (3) a second `useState` resets it with no reload; (4) a helper change; (5) a syntax error shows in LogBox and the fix clears it; (6) a new route file reloads; (7) a new Tailwind class shows; (8) a `server.ts` change, and the list is still live.
- **Not in CI:** device flows are local, as in 5b. CI runs layers (a) and (b) on the three targets.
- **A real phone:** a short checklist with the owner (one iPhone, one Android phone): LAN with `--device`, a refused second device, the local network prompt, the CA install.
- **Depends on it:** the debug binaries (A1), the lock.
- **Mark:** none.

#### G2. What 5e leaves to later

The owner confirms the list. Each item is out of 5e unless the owner moves it in.

- The debugger and the inspector proxy (E3); `/open-stack-frame`.
- Hermes bytecode in dev (B3); lazy routes on native (B5).
- An Expo dev client and the Expo manifest (A1).
- The bundle of a debug binary over TLS on Android; a tunnel; mDNS; a QR code (D1, D4).
- `ferrobase test native` and the test server on a device (sub-project 8).
- The check command for the native network config, and the app scaffold (sub-project 7).
- Source maps of production native bundles.
- macOS and other React Native platforms; Windows hosts.
- Device flows in CI.
- A watch of `node_modules` (as 5d).

- **Options.** 1. The list as it is. 2. Move bytecode in (when N5 shows a slow start). 3. Move the debugger in.
- **Recommendation: 1.**
- **Mark:** none.

## 4. Open questions for the owner

1. **TinyCld and One.** TinyCld is an Expo and expo-router app with the Expo dev client; Ferrobase's client framework is One. Is TinyCld the measure of size and habits only (section 2), or must a TinyCld debug binary load from `ferrobase dev` in 5e (A1, option 2)?
2. **The order of the parts.** 5d stage 2, 5c and 1c are not on `main`. Which merge first? 5e stage 2 needs 5d stage 2; F2 and F3 change with 1c and 5c.
3. **The 5d owner decisions** D16 and D27 to D31 have no answer yet. D28 (bind) and D29 (the guard) are the base of D2 and D3 here.
4. **The device lock.** The brief names "the device lock and one run at a time". No lock is in `e2e-native/` on `main`. Does a lock exist outside the repository (a rule, a script), and must the 5e runner use it?
5. **Real phones.** Which phones can the owner give for the checklist of G1, and when? Spike 2 ran no real Android phone, and the Android network config decision still waits for one.
6. **The usual networks.** Does development on a real phone happen on a home or office network that the owner trusts, or also on shared networks? This sets how strict D3 must be, and if a peer list with fixed addresses is practical (DHCP).
7. **Dev TLS: which part owns it?** The row 5e and sub-project 8 both name dev TLS. Is D4 option 2 (the base in 5e, the rest in 8) the split that the owner wants?
8. **Where the CA lives.** One CA for each user of the machine, or one for each data directory? (D4.)
9. **The port.** Is the README rule "build the debug binary for the dev port" acceptable, or must `ferrobase dev --native` listen on 8081 so that a binary with stock settings works?
10. **The first build time.** What is the limit for the first native dev build of a TinyCld-size app (about 4,800 source files), and for a reload? The numbers of N5 need a bar.
11. **The debugger.** Is a development mode with no JS debugger on native acceptable for the first users (E3)?
12. **Linux.** Must native dev mode be proved on a Linux host with the Android emulator, or is macOS enough for 5e?
