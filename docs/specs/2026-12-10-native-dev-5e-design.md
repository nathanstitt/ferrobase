# Build pipeline, part 5e: native dev mode: design

Date: 2026-12-10
Status: stages 1 to 5 are built (Tasks 1 to 33), with the fingerprint warning of Task 36 (after part 5c) and the documents of Task 34. Task 35 (the native sign-in) is done (part 1c is merged), and the checklist on real phones (`docs/checklists/5e-real-phones.md`) is the owner's: it is not done. Proved on the iOS simulator and the Android emulator: `e2e-native/run-dev.sh` (8 flows, 79 checks on each platform) and `e2e-native/trust-check.sh` (4 checks on each platform; the Android emulator is an AVD with a `google_apis` image). Not proved: a real phone on the LAN, the local network prompt of iOS, the host install of `ferrobase dev trust`, and any use of `--lan` on a real network (tested in the process and on the loopback; `--lan` is allowed with real sign-in). Section 30 lists what the tasks changed in this spec.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 8 ("Dev mode", "OTA"), section 11 ("Dev TLS") and section 12 (row 5e). Builds on part 5b (native bundles, on `main`) and on part 5d (`docs/specs/2026-12-07-build-5d-web-dev-design.md` on the branch `web-dev-5d`; "5d spec N" below is its section N).
Decisions: `.superpowers/sdd/5e-decisions/decisions.md` (the owner accepted each one on 2026-12-10). Research with the options and the evidence: `docs/plans/2026-12-10-native-dev-5e-decisions-research.md` ("research X" below is its decision X).

## 1. Goal

`ferrobase dev --native ios` (or `android`, or both) serves an app to a stock React Native debug binary. The binary loads its JavaScript bundle from the dev server at each start and each reload. After a file change the app on the simulator, the emulator or the phone shows the result with no manual step: a changed component with React Fast Refresh (its state stays), each other change with a reload. A build error shows in the terminal and in LogBox, and the next good build removes it. The web page, the native apps and the backend use one command, one port and one dev session.

The binary is the debug binary of a One app. It has no native change for Ferrobase, so its fingerprint does not change. TinyCld will move to One. Ferrobase follows One only where that is the best technical design: it answers the stock React Native requests, as One does, and it uses its own dev socket and its own rules, as part 5d does.

Part 5e has five stages. Each stage is complete and can ship alone.

| Stage | Contents | Depends on |
|---|---|---|
| 1 | Native dev on the loopback address with full reload: the stock endpoints, the native dev bundle, the native shell, the protocol additions, LogBox errors, the console in the terminal, styles by reload, the backend procedure for phones, `ferrobase dev device`, the debug binaries, the device lock, the device runner | N1, N2, N5; 5d stage 1 |
| 2 | Fast Refresh on native, and the hot style module | N3, N4; 5d stage 2 merged |
| 3 | Source maps of the native dev bundle and of patches, and `/symbolicate` | N6; stage 2, or the record that stage 2 is not built |
| 4 | The LAN listener: `--lan`, `--device`, the guard for phones, the Android debug network config | Stage 1 |
| 5 | Dev TLS: the CA, `dev --tls`, `dev trust` | Stage 4 |

The stages are built in the order 1, 2, 3, 4, 5. Stage 3 comes after stage 2, because its device step and its patch maps use stage 2; when N3 or N4 is refuted, stage 2 is not built and stage 3 follows stage 1. When stage 2 of part 5d is not merged at the end of stage 1, the lane does not start stage 3. It builds first only the tasks of stages 4 and 5 that share no file with a task of stage 2; the plan names them for each task.

## 2. Not in part 5e

Section 23 has the full "later" list. The main items:

- A JavaScript debugger and the inspector proxy (React Native DevTools).
- Hermes bytecode in dev mode. Lazy routes on native.
- An Expo dev client binary and the Expo manifest. A dev client binary that Ferrobase ships.
- The bundle of a debug binary over TLS. A tunnel, mDNS, a QR code.
- OTA updates from the dev server. A change of `ferrobase serve`.
- `ferrobase test native` and the test server (sub-project 8).
- A build of the app binary. Ferrobase does not call Xcode or Gradle; the fixture's own script does.

## 3. What exists

- **Native bundles (5b, `main`).** One Rolldown build of `virtual:one-entry-native`: IIFE, no code splitting, target `es2020`, the prelude as `intro`, block scoping lowered on the final chunk in `render_chunk` (`crates/ferrobase-build/src/native/mod.rs`). The values are production values (`__DEV__` false). No source map. `build-native` has no dev flag and no watch.
  - Later (G39): target `es2020` keeps async generators, and Hermes refuses them. Thus the final chunk, the dev chunk and each patch also lower all async functions and async generators, as Metro's preset does.
- **Rolldown's dev mode builds only ESM.** `experimental.devMode` refuses every other `output.format` (`rolldown-1.3.2/src/utils/prepare_build_context.rs:78`; fact N2, Task 2). One's native dev engine uses ESM for this reason, and rewrites the text for Hermes (`vxrn/src/utils/createNativeDevEngine.ts:598,826-905`). Section 8 has the ESM form of part 5e (ruling R18).
- **Web dev mode (5d, branch `web-dev-5d`).** `DevSession` with one loop, the change source, the merge, the classes, the event stream and the backend procedure (`crates/ferrobase/src/dev/session.rs`); `DevWeb` over `rolldown_dev::DevEngine` 1.3.2 (`crates/ferrobase-build/src/dev.rs`); the dev socket and its frames (`dev/frames.rs`, `dev/clients.rs`); the site in memory (`dev/site.rs`); the guard (`dev/guard.rs`); the runtime part of the dev client, which uses no `window` and no `document` (`crates/ferrobase-build/src/dev/runtime.js`). Stage 1 of 5d is built. Stage 2 (Fast Refresh) is in work.
- **The native e2e runner (5b).** `e2e-native/run.sh` uses release binaries only and has no lock. `e2e-native/build-binaries.sh` builds a release binary in about 7 min (iOS) and 9 min (Android).
- **The fixture's Android network config** permits clear text only to `10.0.2.2` and `localhost` (`e2e-native/fixture/e2e-network/network_security_config.xml`).
- **OTA (5c)** is on `main` and merged into this branch (the fingerprint warning of Task 36 uses it); **auth (1c)** is on `main` and merged into this branch (Task 35). Updates are off in a debug binary (5c, fact F12). 1c removed `--insecure-dev-auth`.

## 4. Facts that are proved

Read in React Native 0.88.0, metro-runtime 0.87.3 and vxrn 2.24.0 in `e2e-native/fixture/node_modules` (research, sections 1.5 and 1.6).

| # | Fact | Evidence |
|---|---|---|
| P1 | iOS finds the server from the user default `RCT_jsLocation`, else `ip.txt` in the app, else `localhost`. The port is `RCT_METRO_PORT` (8081) from the build, or the port in `RCT_jsLocation` | `react-native/React/Base/RCTBundleURLProvider.mm:20,207-222,555` |
| P2 | Android finds the server from the preference `debug_http_host`, else `10.0.2.2` on the emulator, else `localhost`. The port is the resource `react_native_dev_server_port` | `.../modules/systeminfo/AndroidInfoHelpers.kt:21-24,91-100` |
| P3 | `GET /status` must answer the text `packager-status:running`. Else the binary uses its embedded bundle | `RCTBundleURLProvider.mm:97-117`; `.../devsupport/PackagerStatusCheck.kt:81-82` |
| P4 | The bundle request is `GET /<entry>.bundle?platform=<p>&dev=true&lazy=true&minify=false&inlineSourceMap=false&modulesOnly=false&runModule=true&app=<id>` with `Accept: multipart/mixed`. The MIME type of the answer must be `application/javascript` or `text/javascript`. In a multipart answer, the header `X-Http-Status` of the last part is the status | `RCTBundleURLProvider.mm:468-487`; `RCTJavaScriptLoader.mm:271-306`; `RCTMultipartDataTask.m:49,82` |
| P5 | React Native's own HMR client opens `/hot` and speaks Metro's protocol. A frame of an unknown type is a red error screen. The iOS native red screen opens `/hot` itself | `react-native/Libraries/Utilities/HMRClient.js:170-187,245-261`; `React/CoreModules/RCTRedBoxHMRClient.mm:31-48` |
| P6 | React Native calls `injectIntoGlobalHook(global)` itself. `$RefreshReg$`, `$RefreshSig$` and `module.hot` are a contract of Metro's transform with Metro's module system, not with React Native | `react-native/Libraries/Core/setUpReactRefresh.js:21-46`; `metro-runtime/src/polyfills/require.js:270-281` |
| P7 | A phone sends no `Origin` and no `Sec-Fetch-Site` on an HTTP request. React Native on Android puts an `Origin` on a JS WebSocket. Fact N1 saw more: iOS puts `Origin: http://localhost:8081` (the dev server's origin) on each WebSocket upgrade (`/message`, `/hot`, `/inspector/device`); Android puts it on the JS socket `/hot` only | `.../modules/websocket/WebSocketModule.kt:150-151`; facts file, N1 |
| P8 | LogBox posts `{"stack": [...], "extraData": ...}` to `<dev server>/symbolicate` and reads `{"stack": [...], "codeFrame": ...}`. It shows the raw stack when the request fails | `react-native/Libraries/Core/Devtools/symbolicateStackTrace.js:32-52` |
| P9 | One 2.24 runs Rolldown's dev engine for native. It answers the stock paths, replaces React Native's `HMRClient` module with a module that does nothing, and opens its own socket. Its bundle is one chunk with all routes | `vxrn/src/utils/createNativeDevEngine.ts:1012,1927-1966`; `vxrn/src/plugins/reactNativeDevServer.ts:567-724` |
| P10 | One's bundle answer starts the multipart stream before the build, sends a JSON part at an interval, and ends with a part that has `X-Http-Status` | `vxrn/src/plugins/reactNativeDevServer.ts:591-623` |
| P11 | Android uses `https` for its dev requests only when the host text ends with `:443`. iOS takes the scheme from a user default | `.../devsupport/inspector/DevSupportHttpClient.kt:64,70` |

## 5. Facts that are not proved, and the stop gate

Each fact is a task in part A of the plan, before the task that depends on it. The task records "Proved", "Refuted" or "Changed" here and in the facts file (`docs/plans/2026-12-10-native-dev-5e-facts.md`), with the file and line.

| # | Fact | Spike | If it is false |
|---|---|---|---|
| N1 | A debug binary of the fixture loads a plain JavaScript bundle from `ferrobase` on the iOS simulator and on the Android emulator, through `/status` and the bundle request of fact P4. The task also records: the exact query of `/message` and `/hot`; the JSON form that the native red screen shows for a failed bundle; what the binary does with `bytecode=hermes` in the query. **Proved (Task 3, 2026-12-11), with the bundle of the dev engine (the ESM form, N2) on both platforms: `e2e-native/spike/dev-spike.sh`, `<platform>: 5 checks ok, 0 failed`; facts file, N1** | A scratch server with the two paths and a production-form bundle with development values; one device run for each platform | **STOP.** Part 5e has no base |
| N2 (ESM form) | A Rolldown dev build (`experimental.dev_mode`, `lazy` off, no code splitting, ESM, dead code removed) of the native entry, with the native plugin of the product, runs on Hermes after the lowering step, which also makes the text for Hermes (section 8). `import()` and `React.lazy` in app code work in the one chunk, at run time and not only as text. The bundle runs with development values (`__DEV__` true, `NODE_ENV` `development`) in the prelude too, and calls only React's development build. The first form (IIFE) is refuted: `experimental.devMode` builds only ESM (`rolldown-1.3.2/src/utils/prepare_build_context.rs:78`; ruling R18). **Proved (Task 2, 2026-12-11): `crates/ferrobase-build/tests/native_dev_facts.rs`, 10 tests, on the host Hermes VM; the device half is N1** | A kept facts test; the lowered text compiles with `hermesc` and runs in the `hermes` VM of the host (`tools/build-hermesc.sh` builds it), and the test awaits a dynamic import and a `React.lazy` loader | **STOP** when one of the 10 tests fails and no change of the text for Hermes can make it pass. The alternative is a full production-form build for each change, which the owner must accept |
| N3 | A patch that is lowered and run with `eval` and a source URL keeps the state of a component on a device. **Proved (Task 5, 2026-12-11) on the simulator and the emulator: `e2e-native/spike/dev-spike.sh <platform> refresh`, `10 checks ok, 0 failed` (result `refresh`, `count:3` kept, no mount after the update, no reload); neither device has `globalEvalWithSourceUrl`, and the indirect `eval` works; facts file, N3** | The runtime of 5d stage 2 with a stand-in shell that has the 5d contract: the spike calls `applyJs({url, seq, changedIds})`, and the shell's `load` fetches and evaluates the patch. One device run for each platform. "Refuted" is only: the patch ran and the state reset, or the device refused the eval. A patch that did not run is a defect of the spike | Stage 2 does not exist. Stage 1 (full reload) is the result. No stop |
| N4 | The native preamble runs `injectIntoGlobalHook(globalThis)` before React Native's renderer starts, as the first import of the native entry, and React Native's own set-up then finds the same hook. One copy of `react-refresh` is in the bundle. **The build half is Proved (Task 4, 2026-12-11): `crates/ferrobase-build/tests/native_dev_facts.rs`, `n4_*` (the run order `inject`, `react-native`, `entry` in QuickJS; one copy; the footer only in app and package source); facts file, N4. The device half is Proved (Task 5, 2026-12-11): `same=true`, and React Native's renderer commits through that hook (`refresh-hook commit renderer=0`) on both platforms. `renderers` is 0 by design (react-refresh's own hook keeps no renderer in it), so it is no check** | The same run as N3: the preamble keeps the hook that it made, and the screen logs `same=<the kept hook is `__REACT_DEVTOOLS_GLOBAL_HOOK__`>` and the first commit through the hook (`commit renderer=<id>`); false is `same=false` or no commit through the hook. A facts test of the run order (each module adds a marker when it runs), not of the text position | As N3 |
| N5 | The time and the resident size of the first native dev build of the app of 300 routes, the time of the lowering step for its bundle, the size of the bundle, and the time from the bundle request to the first screen on a device. **Proved (Task 6, 2026-12-11), Apple M4 Pro: first build about 0.6 to 0.8 s for each platform, lowering step about 0.3 s, chunk about 8 MB (11 MB lowered), the process with three engines 1.27 GB after the first builds and 1.31 GB after 50 changes, request to start line 1.3 s (simulator) and 3.1 s (emulator); B6 stays; facts file, N5** | Measurement tests (`#[ignore]`), and one device run | The numbers go to the owner (section 28, question 2). They decide if B6 stays (`Always` and the lowering step at a bundle request) and if bytecode or lazy routes move in |
| N6 | The source map of a native dev bundle and of a patch gives the right source line through codegen, Flow strip, worklets, React Compiler and the lowering step. With the ESM form (section 8) the text for Hermes is part of the lowering step: its map covers the module scope and the rewrites, and the lines before the lowered text are the head line and the notice line. **Proved (Task 7, 2026-12-11): `crates/ferrobase-build/tests/native_dev_facts.rs`, `n6_*`, 7 tests (exact lines through each step and for a patch; the view config of a codegen spec maps to the line of its `codegenNativeComponent` call); facts file, N6** | A kept facts test with one `throw` in a compiled component, one in a worklet file and one in a Flow file | Stage 3 is not built: no map, `/symbolicate` answers 404, LogBox shows positions in the bundle. Build errors still have positions (they come from the server). No stop |

**The stop gate.** N1 and N2 stop the plan when they are false: the task commits the facts file, writes the question for the owner, and no later task starts. N3, N4 and N6 have a fallback that removes a stage; the task records it and the plan goes on. N5 gives numbers; it stops only for the limit of question 2.

## 6. The command

```
ferrobase dev --app <dir> --data <dir> [--port <n>] [--native <ios|android>]…
              [--lan <address> --device <IP>…] [--tls [--tls-port <n>]]
              [the flags of 5d spec 5]
ferrobase dev device [--app <dir>] [--port <n>] [--platform <ios|android>]… [--ios-bundle-id <id>] [--json]
ferrobase dev trust [--remove] [--json]
```

- `--native` makes one native engine for each named platform at start. With no `--native`, the command is the command of part 5d, and each native path of section 7 answers as that section says for "no engine".
- `ferrobase dev` starts no program (5d spec 17, rule 9). `dev device` and `dev trust` are other commands, and they start `adb`, `xcrun` and `security`.
- Section 25 has each flag and setting in one table.

### Events

The JSON lines of 5d spec 5 stay. Changes:

| Event | Change |
|---|---|
| `ready` | New fields: `native` (a list of `{platform, build, state}`), `addresses` (a list of `{target, url}`; section 12), and `lanUrl`, `tlsUrl`, `caUrl` when they exist |
| `built`, `failed`, `applied` | New field `platform`: `web`, `ios` or `android`. One change batch gives one `built` or `failed` for each engine that did work |
| `bundle` (new) | `platform`, `build`, `bytes`, `durationMs`, `multipart`. A bundle answer ended |
| `native` (new) | `client`, `platform`, `state` (`connected`, `gone`), `fingerprint?`, `warning?` |
| `log` (new) | `client`, `platform`, `level`, `message`. A phone sent a `log` frame |

Each native engine has its own build number, with the rule of 5d spec 5.

## 7. The stock React Native dev endpoints

The dev server answers these paths on the one listener of `ferrobase dev`. Each answer has the headers of 5d spec 17, rule 5, and `Cache-Control: no-store`. Each request passes the guard (section 13).

| Request | Answer |
|---|---|
| `GET /status` | 200, `text/plain`, the body `packager-status:running` (no line end). With no `--native`: 404, so a debug binary uses its embedded bundle |
| `GET /<any path>.bundle?platform=<p>&…` | The native dev bundle of platform `<p>` (below) |
| `GET /assets/<path>?platform=<p>&hash=<h>` | The file of the asset sink of the engine of `<p>`, with its MIME type. An unknown path: 404. A request with no `platform` goes to the web site (5d) |
| `GET /message` (WebSocket) | The upgrade is accepted. The server sends `{"version":2,"method":"reload"}` as section 16 says. Each frame from the binary is read and dropped. The query names the platform and the app (fact N1): iOS `/message?role=ios`; Android `/message?device=<name>&app=<package>&clientid=BridgelessDevSupportManager`. Neither sent a frame in N1 |
| `GET /hot` (WebSocket) | The upgrade is accepted. The server sends nothing. Each frame is read and dropped (fact P5: the iOS red screen opens it) |
| `POST /symbolicate` | Section 17 |
| `/open-stack-frame`, `/open-url`, `/open-debugger`, `/inspector/*`, `/json/*`, `/debugger-frontend/*`, `/ota/v1/*` | 404. The server starts no program, has no debugger, and serves no update. Fact N1: both binaries ask for `/inspector/device?name=…&app=…&device=…&profiling=false` (a WebSocket upgrade) again and again while the app runs; the 404 must not make a log line for each |

At most 32 sockets of `/message` and 32 of `/hot`. A frame from the binary has at most 64 KiB; a larger frame closes the socket.

### The bundle request

- The path ends with `.bundle`; the name before it has no meaning (`index.bundle`, `.expo/.virtual-metro-entry.bundle`). Only `platform` is read from the query.
- `platform` is absent or is not `ios` or `android`: 400 with the JSON error below. A platform with no engine: 404 with the JSON error, and the message names the flag `--native <p>`.
- `dev=false`, `minify=true` and `bytecode=hermes` do not change the answer: the server makes only a plain, development bundle. The log has one warning for each platform and each such value. Fact N1: the stock iOS debug binary asks with `bytecode=hermes` and runs the plain text; Android does not send the value. So the warning for `bytecode=hermes` from iOS is noise: the server gives none for it.
- The stock requests of fact N1: iOS `GET /index.bundle?platform=ios&dev=true&lazy=true&minify=false&inlineSourceMap=false&modulesOnly=false&runModule=true&excludeSource=true&sourcePaths=url-server&app=<bundle id>&bytecode=hermes`; Android `GET /index.bundle?platform=android&dev=true&lazy=true&minify=false&app=<package>&modulesOnly=false&runModule=true&excludeSource=true&sourcePaths=url-server`. Both with `Accept: multipart/mixed`, no `Origin`; `Host` `localhost:8081` (iOS) and `10.0.2.2:8081` (Android, also with `adb reverse` set).
- A request that comes while a task of that engine runs waits for the end of the task. It then gets the bundle of the last good build. When no build was good (a failed build at start), it gets the JSON error with status 500, which the native red screen shows.
- **The plain answer** (no `multipart/mixed` in `Accept`): status 200, `Content-Type: application/javascript; charset=utf-8`, the bundle text.
- **The multipart answer** (`Accept` holds `multipart/mixed`): status 200 at once, `Content-Type: multipart/mixed; boundary="<b>"`, and a first line of text. While the request waits, the server sends a progress part at an interval of 10 s: `\r\n--<b>\r\nContent-Type: application/json\r\n\r\n{"done":0,"total":1}`. The last part is `\r\n--<b>\r\nContent-Type: application/javascript\r\nX-Http-Status: 200\r\n\r\n<bundle>\r\n--<b>--\r\n`. An error is a last part with `Content-Type: application/json` and `X-Http-Status: <status>`.
- **The JSON error:** `{"type": "<code>", "message": "<text>", "errors": [{"description": "<text>", "filename": "<path relative to the app>", "lineNumber": <n>, "column": <n>}]}`. `type` is the code of the first build error, or `native_dev_disabled`, or `bad_platform`. What the red screens show (fact N1): iOS shows only `message`; Android shows "The development server returned response error code: <status>", the URL, and the whole body as raw text. So `message` holds the whole error in one text (`<file>:<line>:<column>: <description>` of the first error, and the count of the others), and the body stays short JSON with no other field that a person must read.
- The interval timer of the progress parts is the only timer of this path. A test fires it through a hook; no test waits for it.

## 8. The native bundle in dev

The native dev build is the native build of part 5b with these differences. It is a `Build` value of its own (`Build::NativeDev`), as 5d spec 19 says.

| Topic | Production (5b) | Dev |
|---|---|---|
| `__DEV__`, `process.env.NODE_ENV` | `false`, `production` | `true`, `development`; React's development builds |
| `.env` files | Production | The development files of 5d spec 9 |
| Format | Hermes bytecode | Plain JavaScript (decision B3). Bytecode is a later opt-in, after N5 |
| Chunk form | IIFE | ESM, the only form of Rolldown's dev mode; the lowering step makes the text for Hermes (below; ruling R18) |
| Minify | Optional | Dead code only (`dce-only`): no other step, each name stays. React's index then calls only its development build; the dev engine still keeps the production build's module in its graph, as a factory that never runs |
| Engine | One `Bundler` run | `rolldown_dev::DevEngine`, one for each platform, with `experimental.dev_mode` (`lazy: false`, the dev runtime as `implement`) and `incremental_build` |
| Routes | One chunk, each route in it | The same: not lazy (decision B5). A new or deleted route file is a full build and a reload |
| Rebuild | — | `RebuildStrategy::Always` (decision B6): each change makes the patches and the whole chunk |
| Block scoping | Lowered in `render_chunk` | Lowered when a phone asks for the bundle, in the same SWC step as the text for Hermes; the lowered text is kept for the build number (decision B6). A patch is lowered when it is made |
| Source maps | None | Stage 3 (decision B4) |
| Output | A directory, `native.json` | Memory; no manifest, no bundle id |
| React Native's `HMRClient` | The stock module | A module that does nothing (below) |
| React Compiler | The app's setting | The same setting, the same order (5d spec 9) |

- The transforms of part 5b stay, in their order: codegen, Flow strip, worklets, the auto-worklet sites before React Compiler, assets, uniwind's native style module. The read rule, the server-code guard and the env rule do not change.
- **The stub of `HMRClient`.** The native plugin resolves `react-native/Libraries/Utilities/HMRClient` (from each importer in `react-native`) to a virtual module whose default export has the functions of the stock module (`setup`, `enable`, `disable`, `registerBundle`, `log`, `unstable_notifyFuseboxConsoleEnabled`), each with an empty body. So no client speaks Metro's protocol (decision C1). A kept test fails when a later React Native has no module at that path, or when the stock module exports a function that the stub does not have.
- **The text for Hermes (ESM form, ruling R18).** The dev engine gives an ESM chunk; Hermes runs a script. The lowering step (one SWC pass, `native::swc::hermes_dev_text`) makes the text that a phone gets, for the chunk and for each patch:
  - each `export` statement goes: a declaration stays a declaration, `export default <expression>` becomes a statement, an export list goes. An import, or an export with a source, is an error (one chunk has no other module);
  - `import.meta` becomes `({})`;
  - only the `import()` of Rolldown's class `DevRuntime` (in `loadLazyChunk`; its specifier is a template that starts with `/@vite/lazy?id=`) becomes `globalThis.__ferrobase_dev__.load(x)`, the shell's loader. Each other `import()` of app source is an error that names its module: the build puts each `import()` of app code with a plain string into the chunk, so one that stays has a specifier that the build could not resolve (review 3). In a module of a package (`node_modules`) it becomes a promise that is rejected with an error that names the module, as Metro gives at run time (review 7);
  - the statements after the end of the prelude run in one function, `(function() { … })();`. The step adds no strict mode, to the chunk or to a patch: the production IIFE adds none, and the `__commonJS` body of a package is sloppy code (a leaked global, `arguments.callee`), which strict mode breaks (review 7). Rolldown's dev chunk puts the code of an ESM module at the level of the chunk, not in a factory of its own, so no strict mode for ESM modules only can be kept; ESM code runs as in the production IIFE. The step reads the text with no error that only strict mode gives. The prelude ends with the marker `globalThis.__ferrobase_module_scope__ = true;` (an assignment, because the dead-code step drops a statement with no effect), and the step removes the marker. Only that exact statement is the marker; a chunk with no marker, or with two, is an error. So a declaration of a module is no property of the global object (a script-level one can hide a lazy global of React Native). The prelude stays at script scope, because it sets globals on purpose. A patch has no marker (a marker in a patch is an error) and no function: it reaches Rolldown's helpers only through the global `__rolldown_runtime__`, so a script-scope eval of a patch works (Task 2 read a patch of the fixture);
  - a top-level `await` is an error that names its module: the function of the module scope is not `async`. In a patch, Rolldown gives the factory of such a module as an `async` function; that factory is the error (review 7), so no client gets the patch;
  - **a top-level `await` in app code is treated as production treats it** (ruling after review 9; review 11). The production native build refuses it: Rolldown's IIFE gives `invalid_tla_format` (`Module format "iife" does not support top-level await`), for an entry and for a route alike, so production has no bytes to run on Hermes. The dev chunk gives a route with a top-level `await` an `async` initializer (`__esmMin(async () => …)`), which the text step above accepts. So the dev engine reads Rolldown's own flag of each parsed module (the `module_parsed` hook, `TopLevelAwait`), and a build whose graph reaches a flagged module fails when it ends, with or without a client, with the code `invalid_tla_format` and the file of the module (no line: the hook gives no place). The last good build stays;
  - block scoping is lowered.
  The notice of vxrn stays the first line of the text: the dev build has no `post_banner`, and the lowering step writes the notice line again before its output.
- **The head line.** Each bundle answer starts with one line that the server writes for that answer: `var __FERROBASE_DEV__={"session":"<id>","build":<n>,"platform":"<p>","client":"<uuid>","secret":"<secret>"};`. It is at script scope, before the notice line and the prelude. It is not part of the kept text and of no source map. A map of stage 3 counts it as line 1, and the notice line as line 2.
- **The dev footer** (5d spec 9) is in each module of app and package source, as on web.
- One engine for each platform holds about 0.4 to 0.7 GB after a long session (5d fact U8). Two platforms and the web engine are three engines. Fact N5 measures it.
- A Config change (5d spec 7) makes each engine new, and each phone gets `reload`.

### Which paths a native engine gets (G40, 2026-12-22)

Rolldown's dev engine scans each changed file that it gets as an entry. So the session gives a native engine a path of a batch only when the path can change the engine's output:

- A Web or a Style path (5d spec 7) is a change of the engine only on the terms of the web engine (5d spec 7, the Web row): the path is a module of the engine, or a path that a failed import of app code would have read (the engine's missing set). Any other path is dropped for that engine. A `Delete` passes only for a module of the engine or a file of a used asset (the next item). A dropped path gives no event for the platform.
- **Asset scale files.** A scale file of a used asset (`pixel@2x.png`, `pixel@1.5x.png`, also a scale file that is not there yet) is no module id, but the asset module reads it. The engine gives the assets that its entry reaches (`DevNative::asset_files`). A path that is a file of one of them by name (the rule of the asset module: the same name and type, any `@<n>x` scale, with or without the platform; or the real file of a scale file that is a link) passes as a module does, also for a `Delete`. A create, an edit or a delete of such a file makes the asset module again (a new hash and the new scales).
- **`public/`.** A path under `public/` passes only when it is a module of the engine or in its missing set. A file under `public/` that a failed load asked for gives a build; other files under `public/` are the site's work (5d spec 7, the Public row).
- **A style input that is no module.** When a batch drops a Style path (`Create`, `Update` or `Delete`) that is in no set, and the path is a stylesheet that the native style module read or is under a base of its class-scan sources, the session asks the engine for the CSS entries whose style module is no longer current (`stale_style_entries`, from the style inputs that `DevNative` gives). It gives the engine an `Update` of each such entry in place of the path. The class scan runs off the worker thread, one time for each batch and platform. A `Delete` counts: a removed class gives a build.
- **The resolver cache.** A dropped `Create`, `Delete` or `package.json` change can change what a later import resolves to (a new `widget.ts` beside `widget/`). The session tells the engine (`note_dropped`), and the engine clears its resolver cache before its next task, as Rolldown's dev engine does for a changed file that it gets. The web engine does the same, also before a lazy compile.

## 9. The native shell and the dev socket

### Two parts, as on web

| Part | Where | Does |
|---|---|---|
| Shell, phase 1 | In the prelude (`intro`) of the bundle, after the head line | Makes `globalThis.__ferrobase_dev__` from `__FERROBASE_DEV__`: the client id, the queue of frames to send, `reload`, `load`, `send`. It uses nothing of React Native, because the runtime of Rolldown runs before React Native starts |
| Shell, phase 2 | The virtual module `virtual:ferrobase-dev-native-shell`, which the native entry imports after React Native's set-up | Reads the server origin from React Native's `getDevServer()`, opens the dev socket with React Native's `WebSocket`, sends the queue, sends `console` calls as `log` frames, shows errors in LogBox, and calls `DevSettings.reload()` |
| Runtime | The `implement` text (`crates/ferrobase-build/src/dev/runtime.js`), the same file as on web | 5d spec 13 |

- The shell is plain JavaScript with JSDoc types, embedded in the binary, checked by `tsc` (the config of 5d, `tools/dev-client`). It is about 250 lines.
- `load(url)` gets a payload with `fetch` and the header `X-Ferrobase-Dev-Secret`, and runs the text with `globalThis.globalEvalWithSourceUrl(text, url)` when that function exists, else with an indirect `eval` of the text and a `//# sourceURL=` line. `load` fetches only a path of the bundle's origin (review 11): `url` must start with one `/`, have no `\`, and `URL(origin + url).origin` must be the origin of `getDevServer()`. Any other `url` (`@host/…`, `//host/…`, a whole URL) is a rejected promise, and no request goes out, so the secret goes to no other host.
- The shell connects again after a lost socket, with the same client id (5d ruling D34). A page whose session or build is not the server's gets `reload`. Known behaviour, as the 5d shell: the delay before each new socket is a fixed 1 s, with no back-off and no end; a phone whose server is gone tries each second until the app stops.
- A close with 4001 (`CLOSE_BEHIND`: the client fell behind the frames of the server) reloads the app, as the 5d shell does. A close with 4003 reloads one time (below). A frame of the server that is not JSON is written with `console.warn` (not sent as a `log` frame) and dropped; the socket goes on.
- No UI code of Ferrobase runs in the app (decision E1).

### Additions to the dev socket

The socket is `GET /__ferrobase/dev/ws` of 5d spec 13. The frames of part 5d do not change. A web page sends no new field.

| Direction | Frame | Change |
|---|---|---|
| Phone to server | `hello` | New fields: `platform` (`ios` or `android`; absent means `web`), `secret` (required when `platform` is not `web`), `fingerprint` (the runtime version of the binary, when the binary gives one) |
| Phone to server | `log` (new) | `level` (`log`, `info`, `warn`, `error`, `debug`), `message` (text, at most 16 KiB; the shell cuts a message to 4,096 characters) |
| Server to phone | `update` | For a phone, `js.url` is the payload of the engine of its platform; `css` is never set (section 11) |
| Server to phone | `error` | Each error also has `frame`: the text of a code frame that the server made (section 16) |
| Server to phone | `warn` (new, after part 5c) | `message`. The shell gives it to `console.warn` (section 20) |

- **The session secret.** At each start, `ferrobase dev` makes 32 random bytes from the random source of the operating system, as base64url text (43 characters). The secret is in the head line of each native bundle, and in no other answer, no event, no log line and no map.
- A `hello` with a native `platform` and no `secret`, or with a wrong one, closes the socket with the code 4003 and no frame. The comparison takes the same time for each wrong value. A shell whose socket closes with 4003 reloads the app one time and opens no new socket: its bundle is of an earlier start of the dev server, and the new bundle has the new secret.
- A payload of a native engine (`/__ferrobase/dev/payload/<engine>/<file>`) needs the header `X-Ferrobase-Dev-Secret` with the secret, on each listener. Else 403.
- **What the secret does not cover:** `/status`, the bundle request, `/assets`, `/symbolicate`, `/message` and `/hot` come from the stock binary, which cannot carry a value. The peer list of section 13 covers them on the LAN.
- `log` frames: the shell keeps at most 256 frames before the socket is open and drops the oldest. The server writes one line to stderr for each frame (`<platform> <first 8 characters of the client id> <level> <message>`) and the `log` event. It writes each control character of the message as an escape (`\x1b`), so text from a phone cannot move the cursor or change the title of the terminal. It also writes each bidi control (U+202A to U+202E, U+2066 to U+2069) as an escape, so a line cannot show its text in another order. The `log` event escapes U+0085, U+2028 and U+2029 in its JSON line (review 13).
- The shell cuts a message to 4,096 code points, never in a surrogate pair (review 13).
- A `log` frame that does not parse (a lone surrogate, a level that is not known, a message over 16 KiB) is dropped with one warn line, and the socket stays open: the text of the app must not close the dev socket. Each other frame that does not parse closes the socket, as in 5d (review 13).
- **The rate limit of the `log` lines** (review 13). For each client, at most 200 lines in one window of 1 second of the clock. A window starts at the first frame after the last window ended. The frames over the limit get no line; the next frame after the window, or the end of the socket, writes one line `<platform> <client> warn <n> log lines dropped`. No timer runs for it: the count is read when a frame comes or the socket ends. A window that ends with dropped lines and no later frame says so only at the end of the socket.
- A native client counts in the limit of 32 dev sockets.
- **State by engine.** The session has one engine for each of `web`, `ios` and `android`, each with its own engine number and its own build number. The site keeps the payloads by engine: 64 patches for each engine, and a new engine of one platform (a Config change) replaces only the payloads of that platform. The server checks the `build` of a `hello` against the build of the engine of the client's platform, never against the web build. So a phone whose engine has another build number than the web page gets `ready`; it gets `reload` only when its own engine has a newer build, and the bundle that it then loads has that build.

## 10. Fast Refresh on native (stage 2)

- The rules are the rules of 5d spec 11, with no change: the dev footer, the current-module value, the walk in the runtime, `performReactRefresh` once (decision C2). The answer of the owner to 5d D16 (a file with no component runs its importers again) applies.
- **The native preamble** is the first import of the native entry in dev mode. It imports `react-refresh/runtime` (resolved from the directory of `react-native`, so that the bundle has one copy), calls `injectIntoGlobalHook(globalThis)`, sets `globalThis.$RefreshSig$` and `globalThis.$RefreshReg$`, and gives the runtime to the dev runtime. React Native's own `setUpReactRefresh` then finds the same hook (fact N4).
- A build with two copies of `react-refresh` gives the warning `fast_refresh_two_copies`, turns Fast Refresh off for that engine, and each JavaScript change is a reload. Two copies would give no refresh and no error.
- A patch gets the lowering step on the server before it goes into the site. It has `let` in loops too.
- The sync connection rule (5d D17) applies as it is.
- `--no-fast-refresh` turns Fast Refresh off for each engine.
- When N3 or N4 is refuted, this stage is not built. Each JavaScript change is then a reload on native.

## 11. Styles

On native, the stylesheet is a JavaScript module: uniwind's native style module (part 5b). A phone has no `link`.

- **Stage 1.** A batch with a Style path (5d spec 7) makes the native style module again in each native engine. The engine then gives its change as a normal module change, and in stage 1 each JavaScript change is `reload`. A new Tailwind class in a component reloads the app.
- **Stage 2.** The style module is a module that accepts itself (`import.meta.hot.accept()` in its generated text). Its new text runs, uniwind's store gets the new styles, and one refresh draws them. An `update` that has the style module and a component runs the style module first: the walk of the dev runtime takes the last of `changedIds` first, so the session puts the style module (a CSS module id) last. The state of the app stays. Built and proved (Task 24): uniwind's `__reinit` takes a second registration (facts file); the hot module is `StyleMode::Dev { hot: true }`.
- The stage 2 path depends on one fact: uniwind's native runtime takes a second registration. The task of stage 2 proves it against uniwind's own Metro dev mode. If it is false, styles stay a reload, and the README says so.
- The check for each uniwind release (main design, section 8) gets a dev case: the dev style module of the fixture is equal to the output of uniwind's Metro transform in dev mode.
- A style error is a build error (5d spec 12).
- **When the style module is made again** (review 11). Tailwind and uniwind's build code run again only when a change can change the module: a stylesheet that the last module read (the CSS entry, an `@import`ed sheet, Tailwind's own sheets) has other bytes, or a class scan of the same scan sources gives other candidates. The scan is cheap; it runs at the start of each task. A change whose candidates are the same (a line end, a text that adds no new word) keeps the module. The candidates are Tailwind's scanner tokens, not only the classes that make CSS, so a change that adds a new word to a file of the app makes the module again. This is a known cost, accepted in review 13: about 62 ms for each such change on the app of 300 routes (Task 12). A stricter check needs Tailwind's design system to tell a class from a word, which costs about as much as the run.

## 12. How a phone finds the server

`ferrobase dev` prints each address in the `ready` event (`addresses`) and in the log.

| Target | Address that the binary uses | What is necessary |
|---|---|---|
| iOS simulator | `localhost:<port>` | The port: the default `RCT_jsLocation` (`dev device` writes it), or a binary built for the port |
| Android emulator | `10.0.2.2:<port>`, or `localhost:<port>` after `adb reverse` | The port in the binary. `10.0.2.2` is in the Host list (section 13) |
| Android phone on USB | `localhost:<port>` after `adb reverse` | No LAN listener |
| iOS phone on USB | None | The LAN path |
| A phone on the LAN | iOS: `RCT_jsLocation` or `ip.txt`. Android: "Change bundle location" in the dev menu | Stage 4 |

- The port of `ferrobase dev` is `--port` (default 8080), with or without `--native`. A stock binary asks on 8081. The README names the three ways: start with `--port 8081`; build the binary for the port; or, on iOS, let `dev device` write `RCT_jsLocation`. The fixture's debug binaries keep the stock port. Their runner starts `ferrobase dev --port 0` (a free port from the OS, which the `ready` line gives), so another process on 8081 cannot stop a run. It points the app at that port before each start: on iOS `RCT_jsLocation` `localhost:<port>`, on Android the preference `debug_http_host` `localhost:<port>` and `adb reverse tcp:<port> tcp:<port>`, which it removes at the end of the flow. The device side has the host's port: the guard accepts only a `Host` with the listener's port.
- No mDNS and no QR code.

### `ferrobase dev device`

It does the set-up for each running device, and then ends (decision D1).

- **Android:** for each device that `adb devices` gives in the state `device`: `adb -s <serial> reverse tcp:<port> tcp:<port>`.
- **iOS:** for each booted simulator of `xcrun simctl list devices booted --json`: `xcrun simctl spawn <udid> defaults write <bundle id> RCT_jsLocation localhost:<port>`. The bundle id is `--ios-bundle-id`, else the key `ferrobase.iosBundleId` of the app's `package.json`. With neither, the simulators are skipped and the output says why.
- `--platform` limits the work to one platform. `--port` is the port of the running dev server (default 8080).
- Output: one line for each device, or with `--json` one object `{"devices": [{"platform", "id", "name", "action", "ok", "message"}]}`. Exit 0 when each action passed (also with no device), 1 when one failed, 2 for a usage error.
- A program that is not installed (`adb`, `xcrun`) is no error for the other platform: its devices are an empty list with a message.
- Each argument that goes to a program is checked first: the port is a number, the serial and the UDID have only the characters `[A-Za-z0-9._:-]`, the bundle id only `[A-Za-z0-9.-]`. No argument goes through a shell.

### The server URL of the app

In a debug bundle, `@ferrobase/client` has a function `devServerUrl()`: the origin of the bundle (`getDevServer().url`), with the scheme `ws` for the sync socket. An app uses it as its default server, so the simulator, the emulator and a phone need no "connect to server" step. In a production bundle the function gives `null` (the build removes the branch with `__DEV__`). A deep link or the app's own setting can name another server.

## 13. The LAN listener, the `--device` list and the guard (stage 4)

The dev server gives the source text of the app, and the sync path gives data. A phone sends no `Origin` and no `Sec-Fetch-Site` (fact P7), so on a LAN address the browser checks of 5d do not see it. A stock binary cannot carry a secret in its first requests.

### The listeners

- The loopback listener (`127.0.0.1:<port>`) always exists (decision D2).
- `--lan <address>` adds one listener on that address and the same port. The address must be an IP address that an interface of the machine has at start, in a private or IPv4 link-local range (10/8, 172.16/12, 192.168/16, 169.254/16, fc00::/7). `0.0.0.0`, `::`, a loopback address, a public address and a name are a usage error. An IPv6 link-local address (`fe80::/10`, with or without `%<interface>`) is a usage error with its own message: it cannot bind without a scope id, which the option does not take. Use the private address of the interface.
- `--lan` needs one or more `--device <IP>` (at most 16). Each is an IP address in a private or link-local range (a device may be `fe80::…`), written with no scope id: `fe80::7%en0` is a usage error that names the scope. `--device` with no `--lan`, and `--lan` with no `--device`, are usage errors.
- A `--device` that ends in `.0` or `.255`, that is the `--lan` address itself, or that is of the other IP family than `--lan` starts with a warning (it is accepted).
- **The LAN listener serves phones only.** A web `hello` (one with no `platform`) is refused there (close 4003, no frame), and each web payload (`/__ferrobase/dev/payload/<web engine>/…`) gets 403, also with the secret.
- The log says at start which address is open and for which devices.

### The guard

The guard of 5d spec 17 stays. Its lists now come from the listener that took the connection.

| Check | Loopback listener | LAN listener |
|---|---|---|
| Peer address | Not checked (it is a loopback address) | Must be in the `--device` list. Else 403, before the request is read further. The server reads no `X-Forwarded-For` |
| `Host` | `localhost`, `127.0.0.1` or `[::1]`, and `10.0.2.2` when `--native android` is set, each with the listener's port | The `--lan` address with the listener's port, as an IP literal |
| `Origin`, when present | `http` or `https`, a host of the Host list, the listener's port | `http` or `https`, the `--lan` address, the listener's port |
| `Sec-Fetch-Site`, when present | `same-origin` or `none` | The same |
| Response headers | `Cross-Origin-Resource-Policy: same-origin`, `X-Content-Type-Options: nosniff`, no `Access-Control-Allow-Origin` | The same |
| The session secret | For `hello` of a native client and for native payloads | The same, and no web `hello` and no web payload at all (phones only) |

- The TLS listeners of section 14 have the same lists, with their own port. One difference (ruling 1 into Task 33, from decision D4: TLS is for a browser on the LAN): the TLS twin of the LAN listener also serves a web client of a listed device (a web `hello` and web payloads); the plain HTTP LAN listener stays phones only. A TLS listener checks the peer when it accepts the connection, before the handshake (ruling 2 into Task 33): a peer that is not listed is closed at once and holds no place of the handshake queue.
- The sync upgrade (`/ws`) of `dev` accepts the origins of the same lists, because React Native on Android sends an `Origin` (fact P7). It also has the peer check on the LAN listener: the guard is a layer before each route.
- `10.0.2.2` as a `Host` on the loopback listener: a browser page cannot set `Host`, and a DNS name that points at the loopback address has its own name as `Host`. So the entry does not open the server to a page.

### Accepted risk

**The device list is the guard of everything on the LAN listener.** The secret is in the head line of each bundle, and the bundle is guarded by the device list only. So the secret stops only a client that never received a bundle of this session. It does not stop a device that takes a listed IP address. On a hostile network, a device that takes the IP address of a listed phone (ARP) can read the bundle, the assets and the source lines of `/symbolicate`, and with the bundle it has the secret, so it can open the dev socket and read a patch as a phone. After part 1c it cannot use the sync path with no sign-in. This is the class of risk that the owner accepted for plain HTTP in development (main design, section 8). The README states it.

A phone whose DHCP address changes needs a new start with the new `--device`.

## 14. Dev TLS (stage 5)

Decision D4: part 5e builds the base. A debug binary still loads its bundle over HTTP (fact P11). TLS is for a browser on the LAN (which needs it to sign in after part 1c), for the simulator, and for `test-server` of sub-project 8, which uses the same code.

### The CA

- One CA for each user of the machine, in `<config>/ferrobase/dev-ca/` (`ca.pem`, `ca.key`). `<config>` is `~/Library/Application Support` on macOS and `$XDG_CONFIG_HOME` or `~/.config` on Linux. `FERROBASE_DEV_CA_DIR` names another directory (the tests use it).
- The directory has the mode 0700 and the key file 0600. The command refuses a key file that another user can read.
- The CA is made on first use, by `dev --tls` or `dev trust`, in Rust (`rcgen`). The key is ECDSA P-256.
- Valid for 730 days. `basicConstraints` CA with path length 0; key usage `keyCertSign`; extended key usage `serverAuth` only, so a platform that applies the EKU of a CA (Apple, Windows, Firefox) refuses an S/MIME or a code-signing certificate that the CA key signs (CA review). A CA of an older form (no such EKU) is made again at the next start, with a warning that `dev trust` must run again: nothing is live, so there is no upgrade path.
- Each parent of the CA directory must belong to the user or root, with no write access for other users (unless it has the sticky bit). Parents that the command makes have the mode 0700. A server certificate ends no later than the CA, and the CA refuses to sign a name outside its name constraints.
- A start removes the temporary directories that an interrupted creation of the CA left (`.dev-ca.<16 hex>.tmp`), only when the user owns one with the mode 0700 and it is not a link.
- **Name constraints** (critical), permitted: the DNS names `localhost` and `local` (so each `.local` name); the IP ranges 127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, ::1/128, fc00::/7, fe80::/10. A certificate of this CA for a public name is not valid.
- A CA that ends in less than 30 days gives a warning at each start. A CA that ended is an error that names `ferrobase dev trust --remove`.

### `--tls`

- `ferrobase dev --tls` adds an HTTPS and WSS listener beside each HTTP listener, on `--tls-port` (default 8443; 0 is a free port).
- The server certificate is made at each start, in memory: valid for 90 days, key ECDSA P-256, extended key usage `serverAuth`, subject alternative names `localhost`, `127.0.0.1`, `::1`, `10.0.2.2` and the `--lan` address. Its key is not written to a file.
- TLS 1.2 and 1.3 only (`rustls` with its default suites). No client certificate.
- The `ready` event has `tlsUrl` and `caUrl`.
- `GET /__ferrobase/dev/ca.pem` on each listener gives the CA certificate (not the key), as `application/x-pem-file`. A real phone installs it by hand from this URL (iOS: the profile and then the full-trust switch; Android: a user CA). The URL is plain HTTP on the LAN, so a device that takes the server's address (ARP) can give the phone a CA of its own (TLS review of Task 32, item 1). So the `ready` event (`caFingerprint`), the log of `--tls` and the output of `dev trust` give the SHA-256 fingerprint of the CA, and the user compares it with the fingerprint that the phone shows before turning on trust. After the first trust, the phone can get `ca.pem` again from the TLS listener, where its browser verifies the server.
- `GET /__ferrobase/dev/tls-port` on each listener gives `{"port":<tls port>}` (`application/json`, `no-store`; 404 with no `--tls`), behind the same guard as each path. A debug app reads it from the dev server of its bundle, so a server with `--tls-port 0` needs no port in the bundle. `e2e-native/trust-check.sh` (nb-trust-ports) starts `ferrobase dev --port 0 --tls --tls-port 0`, reads both ports from the `ready` line (`url`, `tlsUrl`), points the app at the HTTP port as `run-dev.sh` does, and on Android reverses both ports (removed at exit); the lab's `dev-tls` button reads the TLS port from this path. So a program on 8081 or 8443 does not stop the check.
- The bundle request works on the TLS listener too, but no stock binary asks there.

### `ferrobase dev trust`

- It makes the CA when it does not exist, and installs the certificate:
  - the host: on macOS `security add-trusted-cert -r trustRoot -p ssl -k <login keychain> ca.install.pem` (the system asks the user; `-p ssl`: the CA is trusted for TLS only, and it goes into no other trust store); on Linux it prints the commands of the distribution and runs none (they need root);
  - each iOS simulator that `--udid <UDID>` names: `xcrun simctl keychain <udid> add-root-cert ca.install.pem`;
  - each Android emulator or device that `--serial <serial>` names: `adb -s <serial> push ca.install.pem /sdcard/Download/ferrobase-dev-ca.pem`, and it prints the steps in the Settings app (a stock image installs a user CA only through its UI).
- **Devices are named (rulings R19 and R20).** With no `--udid`, `--serial` or `--all-booted` the command changes the host only. `--all-booted` adds every booted iOS simulator and every running Android emulator (the README and the `--help` text warn that it means all of them). The values are checked as before (section 25, S17).
- **The installers get a checked copy (Trust review).** `ca.pem` must be exactly one PEM block of the type `CERTIFICATE` and must parse as the certificate of this CA (a second block, a trailing block and text outside the block are refused). `trust` encodes the checked certificate again and writes it to a new file `ca.install.pem` (mode 0600, in the 0700 CA directory; an older file or link of that name is removed first), and gives that path to `security`, `simctl` and `adb`. `GET /__ferrobase/dev/ca.pem` gives the same re-encoded certificate. So a file that changes between the check and the install does not reach a trust store. `FERROBASE_DEV_CA_DIR` must be an absolute path (a relative one is refused with an error).
- `--remove` does this (Review 36, item 4). On the host it removes the trust settings of the certificate (`security remove-trusted-cert`); the certificate stays in the login keychain with no trust. On each named Android emulator or device it deletes the copy in Download. On each named iOS simulator it prints the `xcrun simctl keychain <udid> reset` command and does not run it, because that erases the whole keychain of the simulator. It then deletes the CA directory (`ca.key`, `ca.pem`, `ca.install.pem`; a directory with another file is not deleted). It checks the CA directory first, and reads only a `ca.pem` that parses as one certificate with the name of our CA: with another file it removes nothing from a store.
- Output and exit codes as `dev device`.
- The host install changes the trust settings of the user and opens a dialog of the system. So no automated test runs it (section 21): it is a line of the owner's checklist.

## 15. The native network config of a debug binary

Decision D5: part 5e adds the debug overlay to the e2e fixture and documents it. The check command moves to sub-project 7.

- **Android, debug build type:** `android/app/src/debug/res/xml/network_security_config.xml` with clear text permitted for each host and the user CAs trusted (`<base-config cleartextTrafficPermitted="true"><trust-anchors><certificates src="system"/><certificates src="user"/></trust-anchors></base-config>`), and a debug `AndroidManifest.xml` that names it.
- **Android, release build type:** the file that exists (`e2e-native/fixture/e2e-network/network_security_config.xml`; clear text only to `10.0.2.2` and `localhost`, for the test server of the fixture). A product app has clear text off in release.
- `e2e-native/build-binaries.sh` writes both files. The debug file is an input of the debug fingerprint (`ferrobase.nativeFiles.android`), and no input of the release fingerprint.
- A check in the build script: the merged manifest of the release APK does not name the debug file. A release binary with the debug file would ship with clear text on.
- **iOS:** One's prebuild sets `NSAllowsLocalNetworking` in the one `Info.plist` of both configurations. Only a debug binary keeps it: the build script removes it from the `Info.plist` of a release build, and a check refuses a release app that has it (CA review of Task 31; `e2e-native/lib/ios-network-config.sh`). A product app does the same in its own release build. A debug binary for a phone needs `NSLocalNetworkUsageDescription`; the fixture's `Info.plist` gets it. The user allows local network access once.

## 16. LogBox and the errors

Decision E1: stock parts only.

- **The dev menu** is the binary's (shake, Cmd+D, Cmd+M). Its "Reload" asks for the bundle again. "Open DevTools" does nothing (section 23).
- **`reload`.** The shell calls `DevSettings.reload()`. When a platform has no dev socket (the JavaScript of the bundle did not start), the server sends `{"version":2,"method":"reload"}` to each `/message` socket of that platform instead. The query names the platform (fact N1): iOS `role=ios`; Android has no platform value, but its `clientid=BridgelessDevSupportManager` and `device`/`app` values are Android's, so a socket with `app=` and no `role=` is Android. The query also names the app (Android `app=<package>`): N1 saw a second app on the same emulator (another project's debug build) open `/message` on port 8081, so a `reload` goes only to a socket whose `app` is the app's native id when the query has one. The server reads the native ids at its start (Review 16): the Android `applicationId` and the iOS bundle id, from the native project (`android/app/build.gradle`, `ios/*.xcodeproj`), else the Expo config (`app.json`), else the One config (`vite.config.*`, as text); the `app=` of each bundle request adds to them. A socket whose `app` is not one of them never gets a `reload`. **Accepted limit:** iOS sends no `app=` (only `role=ios`), so a `reload` by `/message` of iOS goes to each app on the simulator that connects to the port with no app. The dev socket of the shell is the main reload path; `/message` is used only when the JavaScript of the bundle did not start.
- **An app in its start gets no `reload` by `/message` (G81, 2026-12-23).** Between a good bundle answer and the `hello` of its dev socket, the JavaScript of the app runs and the dev socket is not open yet. A `reload` by `/message` in that window made React Native tear down its context in the middle of the start (a red screen `javaScriptContextHolder is null` from react-native-nitro-modules on Android; only a restart helped). So a bundle request marks its app as in its start when it comes, also while it waits for a task (fix round 1: a request that waits for a Reload task got the `reload` by `/message` while it downloaded the new build). The mark is by the `app=` of the request; a socket with no `app`, as iOS sends, is held while any app of its platform is in its start. A starting app gets no `reload` by `/message`. The start ends at the `hello` of the client of the good answer, at an error answer (a failed build, or a multipart answer that cannot be made), and when the request ends with no whole answer (the binary dropped the connection). A later request of the same app replaces the mark. A new `/message` socket does NOT end a start (fact below). No timer. The late `hello` names the old build and gets `reload` through the dev socket. **Ruling:** a good bundle whose JavaScript stops before its dev socket opens gets no `reload` by `/message`; the developer starts the app again, which makes a new bundle request (cost if wrong: one manual restart in that rare case). On iOS (no `app=` on `/message`), an app killed before its `hello` keeps its mark until the next iOS bundle request of the same app id; until then each iOS `/message` socket gets no `reload` by `/message`. At most 16 apps of a platform are in their start; another app is not marked and gets the `reload` by `/message`, as before.
- **The order of `/message` and the bundle request (fact, from the React Native 0.88.1 sources in TinyCld, 2026-12-23; not seen on a device).** Android: `DevSupportManagerBase` sets `devSupportEnabled` in its constructor and in `onHostResume` (`ReactHostImpl.kt:252`, `:320-323`), which runs `reload()` → `openPackagerConnection` (`DevSupportManagerBase.kt:938-990`, an `AsyncTask`, `DevServerHelper.kt:140-145`), so `/message` usually opens before the bundle request, but not in a fixed order. `onHostPause` closes it (`DevSupportManagerBase.kt:1016`) and `onHostResume` opens it again, and `ReconnectingWebSocket` opens it again 2 s after a close or a failure (`ReconnectingWebSocket.kt:62-71`, `:104-131`): a new `/message` can come in the middle of a start. iOS (bridgeless): `RCTDevSettings.initialize` starts the packager connection (`RCTDevSettings.mm:193-197`, `RCTPackagerConnection.mm:95-101`); `RCTInstance` makes the `DevSettings` module first when the bundle download is complete, before the script runs (`RCTInstance.mm:560-576`), and each reload makes a new instance. So on iOS `/message` opens after the bundle answer, in each start. `RCTReconnectingWebSocket` also opens again after 2 s (`RCTReconnectingWebSocket.m:71-107`).
- **A build error** (the `error` frame of the kinds `build` and `backend`): the shell gives LogBox one entry in the form of a Metro syntax error, which LogBox shows as a screen that the developer cannot close: `SyntaxError: <file>: <message> (<line>:<column>)` and the code frame that the server made. A `clear` frame removes only the entries that the shell added, of its kind (review 11): each entry of the shell carries its kind in `extraData`, and the shell dismisses it through `LogBoxData.dismiss`, also an entry that LogBox adds after the `clear` (LogBox adds an exception in `setImmediate`). The app's own LogBox entries stay; the shell never calls `LogBox.clearAllLogs()`.
- **A CSS syntax error of uniwind's CSS entry** is `css_error` with the file, the line and the column, in the dev build and in the production native build (`build-native`) alike (Task 10; before, `tailwind_error` with no line). uniwind's Tailwind compile has no file name, so the place comes from a parse of the entry. A syntax error of a stylesheet that the entry imports stays `tailwind_error` with no line.
- **A pending schema** (kind `schema`): one `console.warn` with the differences and the command (5d spec 15).
- **A module that throws in a hot update** (kind `update`, stage 2): `LogBox.addException` with the error, not fatal. The app stays as it is.
- **A failed build at start:** the bundle request answers the JSON error (section 7), and the native red screen shows it. The first good build sends `reload` by `/message`.
- **A failed build later:** the server keeps the last good bundle. A phone that loads then gets that bundle, and its `ready` frame has the error.
- **The console.** Section 9: each `console` call is also a line in the terminal.
- The code frame has at most five lines of source, only for a file inside the app that is not hidden (the rule of 5d spec 14).
- LogBox's functions for this (`LogBox.addException`, `LogBox.clearAllLogs`, the syntax-error form) are not a public contract of React Native. A kept test of the shell in QuickJS, with the real `LogBoxData` module of the fixture, fails when the form no longer gives a syntax-error entry.

## 17. `/symbolicate` (stage 3)

Decision E2. Stage 3 exists only when fact N6 is proved.

- **Maps.** Each native dev bundle and each native patch has a source map with the source text: Rolldown's map joined with the maps of codegen, Flow strip, worklets, React Compiler and the lowering step. The names of the sources are relative to the app (`map_source_name` of part 5a). The server keeps the maps in memory. It serves no native map over HTTP: no tool reads one, and each map holds the source of the app.
- **Request:** `POST /symbolicate`, JSON `{"stack": [{"file", "lineNumber", "column", "methodName"}], "extraData"?}`. The body has at most 1 MiB and the stack at most 500 frames. A body that is larger, or that does not parse: 400.
- **Answer:** 200, `{"stack": [...], "codeFrame": {"content", "location": {"row", "column"}, "fileName"} | null}`.
  - A frame whose `file` is a bundle URL or a payload URL of this session is mapped: `file` becomes the source name, `lineNumber` and `column` the source position, and `collapse` is true for a file under `node_modules`.
  - Each other frame comes back as it is. A frame never makes the server read a file by a name from the request: the source text comes from the map.
  - `codeFrame` is for the first mapped frame of a file inside the app that is not hidden; else `null`.
- **Which bundle.** A frame has the URL of the bundle and no build number. The server keeps the maps of the last 4 bundles that it served for each platform, and a record of the last bundle that each peer address loaded. The frames of a request use the bundle of its peer address. Two simulators of one platform have the same peer address; the later load wins, and a frame of the other can map to a wrong line until it reloads. The README says so.
- With no maps (N6 refuted), the path answers 404, and LogBox shows the raw stack (fact P8).

## 18. The backend restart for phones

Decision F1: the procedure of 5d spec 15 with no change.

- A change of server code closes each sync socket with 1012. The client of a phone connects again and resumes with deltas. The app keeps its state.
- Another schema version sends `reload` to each client, also to each phone.
- The sync origin list of `dev` has the dev addresses by itself (section 13).
- **A phone has a local store** (part 2c): the offline write queue in SQLite. After a schema change and a reload, the app opens a store whose entries were made with the old schema. The rule is the rule of part 2c with no addition: the client does not change and does not drop the store; `ready.resumed` is false; each entry goes to the server again; the server applies an entry that the new schema accepts, one time, and refuses each other entry with its normal code, and the refusal leaves the store. A test proves both cases against a restart of the backend in the process.

## 19. Auth in dev

Decision F2. An unverified user id must never be reachable from a network.

### Since part 1c (merged; Task 35)

- `ferrobase dev` has no `--insecure-dev-auth` and no `--dev-user`. Sign-in is real. Test users come from `ferrobase auth create-user`.
- `--public-url` is the loopback URL of the listener by default. Another value is necessary for a browser on the LAN (with `--tls`) and for a provider (OAuth) flow, whose redirect URI is the public URL.
- **A native sign-in** (a request with no `Origin`) over plain HTTP is accepted when the peer is a loopback address or an address of the `--device` list. On the LAN listener the guard lets only those peers in, so each such request passes; the auth router of `dev` still makes the check itself, and does not depend on the guard.
- **A browser sign-in** over plain HTTP on a LAN address is refused with `insecure_transport` (1c). It needs `--tls` and a public URL of `https://<lan address>:<tls port>`.
- The key store of a phone has one entry for each server URL (1c). A phone whose server address changes signs in again.
- The token claim `iss` is the public URL. A phone on the LAN uses another address than the public URL, so the check of a token must not compare `iss` with the `Host` of the request (section 28, question 3).

## 20. OTA beside dev

Decision F3.

- `ferrobase dev` serves no `/ota/v1` path (404).
- A debug binary has updates off (5c, fact F12).
- A release binary that connects to a dev server keeps its embedded bundle and uses only the sync path.
- A phone sends the fingerprint of its binary in `hello` (the runtime version that the shell reads from `One.Updates`). The server puts it into the `native` event and compares it with the debug fingerprint of the app (`ferrobase_build::debug_fingerprint(app, platform, BYTECODE_VERSION)`, built in Task 36 after part 5c). A difference is a warning (`the debug binary was built for another native set (<its value>, now <ours>): build the debug binary again`) in the log, in the `native` event, and on the phone as one `console.warn` (the `warn` frame). The server computes the value for each `--native` platform at start and again after a Config batch (`package.json`, a lock file, a `tsconfig`), on a blocking thread. A computation that fails gives a log warning and no comparison for that platform. A `hello` with no fingerprint gives no warning. The server never refuses a client for its fingerprint: a JavaScript change must not need a new binary.

## 21. The three test layers and the device lock

Decision G1. No test asserts an upper bound of a time, polls with a deadline, or sleeps. Each test waits on an event or a hook.

| Layer | Where it runs | What |
|---|---|---|
| (a) Rust, no device | The three CI targets | The pure functions and the HTTP paths: the stock endpoints, the multipart answer, the JSON error, the guard tables with the new lists and the peer addresses, the secret, the frames, symbolication, the CA and the certificates, the session with a native engine through the channel source |
| (b) The runtime with no device | The three CI targets | The native shell, the runtime and real patches of the engine in QuickJS, with stand-ins for `WebSocket`, `fetch`, `DevSettings` and LogBox (as `tests/dev_runtime.rs` of 5d). The lowered bundle of the fixture in the `hermes` VM on the host, when fact N2 finds that the build script can make it |
| (c) Devices | The Mac, local, not CI | `e2e-native/run-dev.sh <ios\|android>` with the debug binaries of the fixture and Maestro: at most 9 flows for each platform (8, then `unused` for G40). Each flow waits for an event line of the server (`applied`, `bundle`, `native`), not for a time |

The device flows:

1. The app starts from the dev server (the start line has the nonce of this run, and the `bundle` event names the platform).
2. A text change shows, and a counter keeps its value (stage 2; in stage 1 the flow asserted the reload). Built as `refresh`: the counter at 3, the `applied` event `refresh`, no start line, no mount line.
3. A second `useState` resets the counter with no reload (stage 2). Built as `hooks`.
4. A helper change shows; the last step logs a caught error, and its stack has the source file and line (stages 2 and 3). Stage 2 built as `helper`: the new value shows and the counter keeps its value; the caught error step waits for stage 3.
5. A syntax error shows in LogBox, and the fix clears it. Stage 2: the counter is at 2 before the error and after the fix, and the fix is a Fast Refresh (no reload).
6. A new route file reloads the app, and a link opens the route.
7. A new Tailwind class shows (stage 1 with a reload; stage 2 with the state kept). Stage 2 built as `class`: the counter at 2, the class `pt-[37px]`, the `applied` event `refresh`, the line `[fixture] dev-pad 37`, the counter still 2, no start line.
8. A `server.ts` change: the next note has the new prefix, and the list is still live.
9. A new file that no module uses (`native-lab/notes.md`) gives no build, and the next edit has no `failed` event and no error on the screen; then an import of a file that is not there fails, and the new file repairs it with no edit of the importer (G40, built as `unused`).

**Device coverage that the first eight flows do not have (decisions C2 and C3).** The device flows prove a text change, a hook change, a helper change, an error and its fix, a new route, a new class and a server change, each with one update at a time on one platform. Four cases of the Fast Refresh rules have layer (b) tests only (`crates/ferrobase-build/tests/native_dev_shell.rs`) and no device flow:

- a module that throws in an update (the app stays, LogBox shows the error, the next good update removes the entry, the pending modules run again);
- a gap in `seq` (the app reloads one time, and `applied` is sent before the reload);
- two updates in one run of the shell, and two `update` frames that come in one tick (they run one after the other);
- two platforms at one time (an iOS phone and an Android phone, each with its own patches).

Task 34's checklist of the real phones, or a later flow, covers them on a device. Until then a defect that only a device shows in these four cases (for example the order of Hermes jobs) is not found by CI.

**The device lock.** One device run at a time on a machine. `e2e-native/run.sh`, `e2e-native/run-dev.sh` and `e2e-native/build-binaries.sh` take one lock before their first device or build step: the file `${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}/device.lock`, held as a `flock` lock on a descriptor that the runner's own shell opens, so that each child of the run inherits it (review 3: a lock that only a `lockf` process holds ends with that process, and the children of a killed runner then run with no lock). The lock is free only when the last process that holds the descriptor ended. The runner runs as the leader of its own process group, and a guard process stops the whole group with `kill -9` when the runner ends, also after a `kill -9` of the runner. A daemon that leaves the group (the `adb` server) starts with the descriptor closed. A run that finds the lock held stops at once with the exit code 75 and a message that names the lock file; it does not wait. Only that refusal gives the message. The file is outside the repository, so each worktree uses the same lock.

**A device run cannot wait for ever.** Each blocking read of a runner ends on its event line, and also when the server exits, when a `failed` event comes in place of a good build, when the process of the app exits or crashes, and when the source of the watcher (Android's `logcat`) ends. The stream of events is a file that each writer appends to, so the server's output never waits for a reader (review 3). The runner watches the process (its pid on the host for a simulator, an `adb` event line for Android), not the time. A crash fails the run and releases the lock.

**Trust in tests.** No unattended test changes the keychain or the trust settings of the user. The unit tests verify a chain with rustls and webpki, with the CA as the only root. The simulator check adds the root with `xcrun simctl keychain <udid> add-root-cert`, which opens no prompt, and resets that keychain at its end. The Android emulator check adds a user CA through `adb`, only on the emulator of the run. The host half of `ferrobase dev trust` on macOS is on the owner's checklist.

**A real phone.** A checklist with the owner (`docs/checklists/5e-real-phones.md`), for one iPhone and one Android phone: the LAN with `--device`; a second device that is refused; the local network prompt of iOS; the host install with `ferrobase dev trust` on the Mac, and `--remove`; the CA install on each; a browser sign-in on the phone over TLS (after 1c); a release app beside a running dev server (section 20).

**CI** runs layers (a) and (b). Device flows are local, as in part 5b.

## 22. Tests that prove it

Each security property has one named test. The file is in `crates/ferrobase/` unless the row says otherwise.

| # | Security property | Test |
|---|---|---|
| S1 | A LAN listener answers 403 to each peer address that is not in the `--device` list, for each path, also `/status`, the bundle and `/ws` | `tests/dev_lan.rs::a_peer_that_is_not_listed_gets_403_on_every_path` |
| S2 | The LAN listener refuses a `Host` that is not the `--lan` address with its port | `src/dev/guard.rs::the_lan_host_must_be_the_lan_address` |
| S3 | `10.0.2.2` is a `Host` only on the loopback listener, and only with `--native android` | `src/dev/guard.rs::the_emulator_host_is_only_for_android_on_loopback` |
| S4 | The browser rules of 5d (own `Origin`, `Sec-Fetch-Site`, CORP, no CORS header) hold on each listener | `tests/dev_lan.rs::the_browser_rules_hold_on_each_listener` |
| S5 | A native `hello` with no secret or a wrong secret closes the socket with 4003, and the client is not registered | `tests/dev_native_socket.rs::a_native_hello_with_a_wrong_secret_is_closed` |
| S6 | A native payload with no secret header gets 403 | `tests/dev_native_socket.rs::a_native_payload_needs_the_secret` |
| S7 | The secret is only in the head line of a native bundle: not in an event, a log line, a frame, a map, a web file or an error answer | `tests/dev_native.rs::the_secret_is_only_in_the_head_line` |
| S8 | The secret is new for each start and comes from the random source of the system | `src/dev/secret.rs::two_secrets_differ_and_have_256_bits` |
| S9 | `--lan` with no `--device` is refused; `0.0.0.0`, a public address and a name are refused | `tests/dev_command.rs::the_lan_flags_that_are_refused` |
| S10 | The listener binds only the named addresses | `tests/dev_command.rs::the_listeners_are_loopback_and_the_lan_address_only` (needs a private address on an interface, which CI gives the Linux and macOS runners; `cfg(unix)`: **not built on Windows**) |
| S11 | `/symbolicate` reads no file by a name from the request, refuses a body over 1 MiB, and gives source lines only for a file inside the app that is not hidden | `tests/dev_symbolicate.rs::a_frame_cannot_name_a_file_to_read` |
| S12 | A `log` frame cannot write a control character to the terminal | `src/dev/native_log.rs::control_characters_are_escaped` |
| S13 | An unknown `.bundle` platform, a path with `..` in `/assets`, and an asset that the engine did not make give an error answer and read no file | `tests/dev_native.rs::a_bundle_or_asset_request_cannot_read_a_file` |
| S14 | The CA has the name constraints, a path length of 0 and 730 days; a certificate that it signs for a public name does not verify | `src/dev/ca.rs::a_certificate_for_a_public_name_does_not_verify` |
| S15 | The CA key file has the mode 0600, and a key that another user can read is refused | `src/dev/ca.rs::the_key_file_is_private` |
| S16 | The server key of `--tls` is not written to a file, and the CA key is in no answer | `tests/dev_tls.rs::no_key_leaves_the_process` |
| S17 | `dev device` and `dev trust` give no argument to a shell and refuse a serial, a UDID or a bundle id with other characters | `src/dev/device.rs::an_argument_with_shell_characters_is_refused` |
| S18 | `ferrobase dev` starts no program, with each flag | `tests/dev_command.rs::dev_starts_no_program` |
| S19 | After 1c: a native sign-in over plain HTTP from a peer that is not loopback and not listed is refused | `tests/dev_auth.rs::a_native_sign_in_from_an_unlisted_peer_is_refused` |
| S20 | A release APK of the fixture does not have the debug network config | `e2e-native/build-binaries.sh`, the check `release manifest has no debug network config` |
| S21 | The dev server serves no update: `/ota/v1/*` is 404 | `tests/dev_native.rs::no_ota_path_is_served` |
| S22 | `dev trust` with no device flag runs no program for a simulator or an emulator, and a named device is the only one that changes | `tests/dev_command.rs::dev_trust_with_no_device_flag_runs_no_device_program`, `dev_trust_changes_only_the_named_devices` |
| S23 | A `ca.pem` that is not exactly one certificate (a second block) is refused, and the installers get the re-encoded copy `ca.install.pem` (mode 0600) | `src/dev/ca.rs::a_ca_file_with_more_than_the_one_certificate_is_refused`, `the_install_file_is_private_and_holds_the_checked_pem` |
| S24 | `dev trust --remove` reads only a certificate of our CA in a private directory, and `FERROBASE_DEV_CA_DIR` must be absolute | `src/dev/ca.rs::the_removal_reads_only_a_certificate_of_our_ca_in_a_private_directory`, `a_relative_ca_dir_from_the_env_is_refused` |
| S25 | A debug binary with another fingerprint gets a warning, and stays registered | `tests/dev_native_socket.rs::a_native_hello_with_another_fingerprint_gets_a_warning_and_stays` |

The other proofs:

- **The stock endpoints (Rust):** `/status` with and without `--native`; the plain bundle; the multipart bundle with one progress part that a hook fires; the JSON error for a failed first build, a bad platform and a platform with no engine; a request that waits for a task; `/message` gets `reload` only when the platform has no dev socket; `/hot` gets no frame.
- **The engine facts (Rust, `crates/ferrobase-build/tests/native_dev_facts.rs`):** N2, N4 (the chunk order), N6; the stub of `HMRClient`; one copy of `react-refresh`.
- **The session (Rust, the channel source):** a change gives one `built` for each engine with its `platform`; a native client gets `reload` in stage 1 and `update` in stage 2; a syntax error gives `failed` for each engine and an `error` frame with the code frame; a new route file gives a full build and `reload`; a Style path makes the native style module again; a Config change makes each engine new; a build error at start, then the fix, gives `reload` by `/message`; a web patch and a native patch both stay served, and a new engine of one platform keeps the payloads of the others; a phone whose engine has another build number than the web page gets `ready` and no loop of reloads.
- **The shell (QuickJS):** the queue before the socket; `hello` with the platform and the secret; `log` frames and the limit of 256; the LogBox form of a build error and its clear; `reload`; a patch that runs with a source URL; a reconnect with the same client id.
- **The backend (Rust and the client's tests):** the sync origins of the dev addresses; the old-schema store of section 18.
- **Devices:** the 8 flows of section 21, on the iOS simulator and the Android emulator.

## 23. Later

Out of part 5e (decision G2). Each item names where it can go.

- The debugger and the inspector proxy; `/open-stack-frame` (after 5e, with use of the product as evidence).
- Hermes bytecode in dev; lazy routes on native (after the numbers of N5).
- An Expo dev client and the Expo manifest.
- The bundle of a debug binary over TLS on Android; a tunnel; mDNS; a QR code.
- `ferrobase test native` and the test server on a device (sub-project 8).
- The check command for the native network config, and the app scaffold (sub-project 7).
- Source maps of production native bundles.
- macOS and other React Native platforms; Windows hosts.
- Device flows in CI.
- A watch of `node_modules` (as 5d).
- A LAN address in a carrier range (100.64.0.0/10, as some VPNs give).

## 24. Risks

| Risk | Effect | What limits it |
|---|---|---|
| React Native changes the path or the exports of `HMRClient` | The stock client speaks Metro's protocol to a server that has none: a red screen | The kept test of section 8 |
| LogBox's internal form changes | A build error shows as a normal error, or not at all | The kept test of section 16; the terminal always has the error |
| `rolldown_dev` with `lazy` off and one ESM chunk behaves in another way than with the web options, or a later Rolldown puts other module syntax into the chunk | No native dev bundle | Fact N2 (ESM form), with a stop; the step of the text for Hermes fails with an error that names the syntax |
| The first native dev build of a large app is slow or needs much memory | Dev mode is not usable for an app of TinyCld's size | Fact N5; bytecode and lazy routes are the two later options |
| Three engines in one process | About 2 GB after a long session | Fact N5 measures it; `--native` names only the platforms in use |
| The lowering step loses map positions | Wrong lines in LogBox | Fact N6; the fallback is no map |
| Two copies of `react-refresh` | No refresh and no error | The warning and the fallback of section 10 |
| A device takes the address of a listed phone | It reads the source | Section 13, the accepted risk; the secret; sign-in after 1c |
| The CA key leaks | Each device that trusts the CA accepts a forged certificate for a local name | The name constraints, the file mode, 730 days, `trust --remove`; the README |
| A release binary built with the debug network config | Clear text in production | The check S20; the check command of sub-project 7 |
| Two simulators of one platform | `/symbolicate` can use the map of the other bundle | The README limit of section 17 |
| Part 5d changes under this part | Merge conflicts in `dev/session.rs` and `dev.rs` | 5e merges the 5d branch at each clean point; it changes the shared files in small, named places |
| `dev trust --all-booted` | Each booted simulator and each running emulator gets the CA, also one of another project | The flag is an opt-in with a warning in `--help` and the README; with no device flag only the host changes (R19) |
| The session secret does not stop a device that has a listed address | See the accepted risk of section 13 | Unchanged: the device list is the guard; the README says it |
| A phone downloads the CA over plain HTTP | Another device can give it a CA of its own | The SHA-256 fingerprint in `ready`, the log and the output of `dev trust`, compared on the phone before trust (R21 and section 14) |

### Accepted risks of the tasks (the owner can veto each one)

- The server gives no warning for a bundle request with `bytecode=hermes` of an iOS binary (Task 3).
- A request to `/inspector/*` gets 404, and the log has no line for each one (Task 3).
- The dev Hermes text is sloppy mode everywhere, as the production IIFE is: the ESM modules sit at the top level of one chunk, and no place is left for per-module strictness. A package that needs strict mode behaves as it does in production (Review 7).
- The guard process of the device lock does not kill the process group when the guard itself dies; the lock stays held, so no second run starts (fails safe) (Review 3).
- `dev device` runs `adb reverse` on every adb device, also a phone on USB that is not an emulator (spec 12).
- On iOS the server reads the app id of the native project at start; a project it cannot read gets no `app=` filter for `/message` (R26).
- `MAESTRO_DRIVER_STARTUP_TIMEOUT=600000` in the device runners is the named exception to "no upper bound of a time": Maestro's driver start takes long under a loaded host (Task 25). The runners' own reads wait on events and have no limit, so a device whose system died (a new AVD in its first boot, for example) hangs a run until the owner stops it.
- A style change with a new scanner word reruns the style module (about 62 ms for the app of 300 routes) (Review 12).
- A debug fingerprint that cannot be computed (no installed One, no link-set file) gives a log warning and no comparison for that platform (Task 36).
- Open item (G40, 2026-12-22): the engine reads a `package.json` of a failed import (web and native) only when its canonical path is inside the roots, with `O_NOFOLLOW`, a regular-file check and the same (dev, ino) before the open and after it. A parent directory that becomes a link before the first stat and goes back before `canonicalize` is not refused: that needs several swaps by a user who can write the project tree, while the dev server runs. Effect: the dev server can read one `package.json` outside the roots (at most 1 MiB) as resolution data. The full fix is `openat2` with `RESOLVE_BENEATH` from the root directory, which is Linux only; macOS has no equal call, so the fix waits for a portable form.

## 25. Each setting and flag

| Flag or setting | Command | Default | Meaning | Stage |
|---|---|---|---|---|
| `--app <dir>`, `--data <dir>` | `dev` | Required | As 5d | 5d |
| `--port <n>` | `dev` | 8080 | The port of each HTTP listener; 0 is a free port | 5d |
| `--no-fast-refresh`, `--watch-poll` | `dev` | Off | As 5d; `--no-fast-refresh` is for each engine | 5d |
| `--public-url <url>` | `dev` | The loopback URL of the listener | As `serve` (1c). Removed in Task 35: `--insecure-dev-auth` and `--dev-user` | 1c |
| `--native <ios\|android>` | `dev` | None | One native engine for the platform; can be given two times | 1 |
| `--lan <address>` | `dev` | None | One more listener on this private address of the machine | 4 |
| `--device <IP>` | `dev` | None | A peer address that the LAN listener accepts; 1 to 16 times; required with `--lan` | 4 |
| `--tls` | `dev` | Off | An HTTPS listener beside each HTTP listener | 5 |
| `--tls-port <n>` | `dev` | 8443 | The port of each HTTPS listener; only with `--tls` | 5 |
| `--public-url <url>` | `dev` | The loopback URL | After 1c: the public URL of 1c | After 1c |
| `--app <dir>` | `dev device` | None | Reads `ferrobase.iosBundleId` of its `package.json` | 1 |
| `--port <n>` | `dev device` | 8080 | The port of the running dev server | 1 |
| `--platform <ios\|android>` | `dev device` | Both | Only the devices of this platform | 1 |
| `--ios-bundle-id <id>` | `dev device` | The `package.json` key | The bundle id for `RCT_jsLocation` | 1 |
| `--json` | `dev device`, `dev trust` | Off | One JSON object on stdout | 1, 5 |
| `--remove` | `dev trust` | Off | Remove the CA from the stores and delete it | 5 |
| `--udid <ID>`, `--serial <ID>` | `dev trust` | None | A simulator or an emulator (or device) that gets or loses the CA; any number of times. With none of these and no `--all-booted`, only the host changes | 5 |
| `--all-booted` | `dev trust` | Off | Also every booted iOS simulator and every running Android emulator (all of them: the help text and the README say so) | 5 |
| `ferrobase.iosBundleId` | `package.json` | None | The bundle id of the app's iOS binary | 1 |
| `ferrobase.reactCompiler` | `package.json` | On | As 5d, for each engine | 5d |
| `FERROBASE_DEV_CA_DIR` | Environment | The user's config directory | The directory of the CA; must be an absolute path | 5 |
| `FERROBASE_E2E_AVD` | Environment (runners) | `Medium_Phone` (`ferrobase_e2e_google_apis` for `trust-check.sh`) | The Android AVD of a run. `trust-check.sh` needs a `google_apis` image (a Play Store image refuses `adb root`) | 5 |
| `FERROBASE_DEVICE_LOCK_DIR` | Environment (runners) | `~/Library/Caches/ferrobase` | The directory of the device lock | 1 |
| `FERROBASE_E2E_IOS_DEVICE`, the Android variables of `e2e-native/lib/android.sh` | Environment (runners) | As 5b | The device of a run | 5b |

Constants (no flag): 32 sockets for each of the dev socket, `/message` and `/hot`; 64 KiB for a frame; 16 KiB for a `log` message; 256 queued `log` frames; 1 MiB and 500 frames for `/symbolicate`; 4 kept bundle maps for each platform; 64 kept patches for each engine; 10 s between progress parts; 10 s for the load of a patch in the native shell (`LOAD_MS`; the timer ends when the load ends); one `/symbolicate` request at a time for each platform; 16 `--device` values; 730 days (CA); 90 days (server certificate).

## 26. Decisions

`Owner`: decided by the owner on 2026-12-10 (the letters are those of the research). `Ruling`: made in this spec, easy to reverse; the owner can veto.

| # | Decision | Mark |
|---|---|---|
| A1 | The proof is on the debug binary of a One app (the e2e fixture) | Owner |
| A2 | Facts N1 to N6 are part A of the plan, with a stop gate | Owner |
| B1, B2 | The bundle comes from the dev server at the stock paths, on the one listener; `--native`; a stock binary, no new fingerprint | Owner |
| B3 to B6 | Plain JavaScript; dev-only maps (fallback none); not lazy; `Always` with the lowering step at a bundle request | Owner |
| C1 to C3 | The 5d dev socket with a native shell and a stub of `HMRClient`; Fast Refresh in stage 2 with a native preamble; styles by reload, then a hot style module | Owner |
| D1 to D5 | `dev device`; loopback by default, `--lan` with a required `--device` list; a session secret; the dev TLS base; the debug network overlay in the fixture | Owner |
| E1 to E3 | Stock parts only; `/symbolicate`; no debugger | Owner |
| F1 to F3 | The 5d restart procedure; no `--insecure-dev-auth` with `--lan`; no OTA from dev, a fingerprint warning | Owner |
| G1, G2 | Three test layers, at most 8 flows, a device lock, a checklist; the later list | Owner |
| R1 | Five stages, built in the order 1 to 5. Stage 3 comes after stage 2. A task of stage 4 or 5 goes before stage 2 only when it shares no file with stage 2 (changed after the pre-flight review of the plan) | Ruling |
| R2 | The secret and the client id are in a head line that the server writes for each bundle answer, so the kept bundle text holds no secret | Ruling |
| R3 | The secret is required for a native client on the loopback listener too (one rule) | Ruling |
| R4 | The shell has two phases, because Rolldown's runtime runs before React Native | Ruling |
| R5 | `--lan` and `--device` take only private and link-local addresses | Ruling |
| R6 | The HTTPS listener has its own port, `--tls-port`, default 8443 | Ruling |
| R7 | The server certificate lives in memory and is new at each start | Ruling |
| R8 | The server serves no native map over HTTP | Ruling |
| R9 | `/symbolicate` selects the bundle by the peer address | Ruling |
| R10 | One lock for the machine, in a directory of the user, for each device runner; a held lock is a refusal, not a wait | Ruling |
| R11 | The fixture's debug binaries keep the stock port 8081; the runner starts the dev server on a free port and points the app at it (section 12) | Ruling |
| R12 | The iOS bundle id of `dev device` is a flag or a `package.json` key | Ruling |
| R13 | `reload` goes to `/message` only when the platform has no dev socket | Ruling |
| R14 | On Linux, `dev trust` prints the host commands and runs none | Ruling |
| R15 | The site keeps payloads and the build number by engine, and a `hello` is checked against the build of the client's platform | Ruling |
| R16 | No automated test changes the user's trust settings; the host install of `dev trust` is on the owner's checklist | Ruling |
| R17 | The 4 GB limit of fact N5 is for the whole process with the three engines | Ruling |
| R18 | The native dev chunk is ESM (Rolldown's dev mode builds no other form). The lowering step at a bundle request makes the text for Hermes: no `export`, no `import.meta`, the runtime's `import()` through the shell's loader, the modules in one function after the prelude. Minify is dead code only. The notice comes one time (section 8). Made by the coordinator on 2026-12-11 under the owner's rule "the design that makes the most technical sense", after fact N2 refuted the IIFE form | Ruling |
| R19 | `ferrobase dev trust` changes a simulator, an emulator or a device only when it is named (`--udid`, `--serial`); `--all-booted` is the opt-in for all of them, and with none of these flags only the host changes. Reason: a stock simulator can belong to another project, and the CA is a root there (the incident of Task 21 had the same cause). After the review of Task 33 | Ruling |
| R20 | The Android test emulator of `trust-check.sh` is an AVD with a `google_apis` image (`ferrobase_e2e_google_apis`, installed with `sdkmanager`): a Play Store image refuses `adb root`, which the user-CA install needs. A local SDK download, easy to undo | Ruling |
| R21 | `ca.pem` must be exactly one `CERTIFICATE` block in the form of our CA; the installers and `GET /__ferrobase/dev/ca.pem` use the re-encoded checked certificate (`ca.install.pem`); `--remove` reads only such a certificate; `FERROBASE_DEV_CA_DIR` must be absolute (Trust review of Task 33) | Ruling |
| R22 | The plain HTTP LAN listener serves phones only; the TLS twin of the LAN listener also serves a web client of a listed device (D4), and each listener checks the peer before it reads the request, the TLS one before the handshake (LAN review, TLS review) | Ruling |
| R23 | The CA has `serverAuth` as its only extended key usage and is trusted for TLS only (`-p ssl`); `server_certificate` refuses a public name or address; a start removes the temporary CA directories of an interrupted creation (CA review) | Ruling |
| R24 | The iOS key `NSAllowsLocalNetworking` is in the debug binary only (the check `check-release` refuses it in a release binary); the debug binary record holds a hash of the files of the debug network overlay, so a changed overlay makes the binary stale (Task 30 and the CA review) | Ruling |
| R25 | Dev bundles carry one notice line (not the text "production values"); top-level `await` in dev is refused where production refuses it (Rolldown's `TopLevelAwait` flag); a computed `import()` in app code is refused at the lowering step, and in `node_modules` it throws at run time | Ruling |
| R26 | `/message` sends `reload` only to the sockets of the app's own `app=` id, which the server reads from the native project at start (an iOS project that the server cannot read gets no filter: accepted) | Ruling |
| R27 | A fingerprint that differs from the debug fingerprint of the app is a warning and never a refusal; the shell reads the fingerprint from `One.Updates` (the `One` object: the namespace of `one` has no `Updates` member in a bundle) (Task 36) | Ruling |

## 27. The stages in order

Part 5e builds on the branch `web-dev-5d` until part 5d is merged. Precondition: `web-dev-5d` contains the 2c merge of `main` (`a74dff4c`); the 5d lane merges `origin/main` into it first. The first task then merges that branch into `native-dev-5e`. At each clean point the lane merges the new head of `web-dev-5d` (no rebase). After part 5d is merged into `main`, the lane merges `origin/main` and uses only `main`. No pull request of part 5e opens before part 5d is merged.

1. **Part A:** the base (the 5d merge, the device lock, the debug binaries), then N2 (with the development values of the prelude), N1, N4, N3, N5, N6. N3 needs `applyJs` of 5d stage 2; when the base does not have it, N3 is the first task of stage 2. The stop gate of section 5.
2. **Stage 1.** It needs stage 1 of 5d, which is built.
3. **Stage 2.** It starts only after stage 2 of 5d is merged into the lane's base, and only when N3 and N4 are proved. While it waits for 5d, the lane does only the tasks of stages 4 and 5 that share no file with stage 2 (the values of `--lan` and `--device`; the CA), and then comes back.
4. **Stage 3** (when N6 is proved), after stage 2 or after the record that stage 2 is not built.
5. **Stage 4.** The command refuses `--lan` until part 1c is merged.
6. **Stage 5.**
7. **After other parts:** the auth task after part 1c is merged (Task 35, open); the fingerprint comparison after part 5c is merged (Task 36, built); the checklist on real phones with the owner (written in Task 34, not yet done by the owner).

## 28. Questions for the owner

1. **`--lan` before part 1c.** 5d D30 says that `dev` needs `--insecure-dev-auth`, and F2 says that `--lan` is refused with it. Together, no LAN listener can start before part 1c is merged. Recommendation: accept this. Stage 4 is built and tested in the process; the command refuses `--lan` with a message that names part 1c; the checklist on real phones waits for 1c.
2. **The bar for fact N5.** No limit is set for the first native dev build of a large app. Recommendation: no limit in a test. The plan stops and asks the owner when the first build of the app of 300 routes takes more than 20 s, or the process holds more than 4 GB, on the Mac; below that it goes on with decision B6.
3. **Part 1c and a phone on the LAN.** 1c does not say that the check of a token ignores the `Host` of the request, and it does not say what a native sign-in over plain HTTP gets. Recommendation: the 1c spec states that `iss` is compared only with the configured public URL; the rule "loopback or `--device`" is built in 5e's task after 1c, in `dev` only, and `serve` keeps 1c's rule.
4. **Real phones.** Which iPhone and which Android phone does the owner give for the checklist, and when? Recommendation: after stage 4 and part 1c. Stages 1 to 3 merge with no phone; stage 4 gets the state "built" only after the checklist passed.
5. **The device lock** (ruling R10). The research names one lock for each device in `e2e-native/out/`. That directory is in a worktree, so two worktrees would not see the lock of the other, and two device runs at one time overload the Mac. Recommendation: one lock for the machine in `~/Library/Caches/ferrobase/`, for `run.sh`, `run-dev.sh` and `build-binaries.sh`.
6. **Linux hosts.** Must a device run be proved on a Linux host with the Android emulator? Recommendation: no. Layers (a) and (b) run on the three CI targets; the device layer, `dev device` and `dev trust` are proved on macOS only, and the README says so.

## 29. Changes to other documents when this part is built

- The main design, section 8 ("Dev mode"): native dev mode is proved; the bundle comes from the dev server at the stock React Native paths; no Metro protocol. Section 11 ("Dev TLS"): the CA is for each user and has name constraints; the debug bundle stays on HTTP; the scaffold items stay with sub-project 7. Section 12: the state of row 5e.
- The 5d spec, sections 13 and 17: the `hello` fields, the `log` frame, the lists of the guard by listener.
- The 1c spec: question 3.
- The 5c spec, section 18: the fingerprint warning of dev mode uses `debug_fingerprint`.
- The README: a section for native dev mode (the flags of section 25, the addresses of section 12, the limits of sections 13 and 17, the risk of the CA, "no debugger", and `MALLOC_ARENA_MAX` as 5d has it).

Task 34 did the changes to the main design (sections 8, 11, 12), the 5d spec (sections 13 and 17) and the README. The 5c spec already says what it must (section 18). The 1c spec (question 3) waits for part 1c.

## 30. Corrections after the plan was written

Each change that a task or a review made to this spec, in the order of the work. The sections above have the final text; this list says what moved and why.

**Part A and the base**

- **N2 was refuted as written** (Task 2, `a7cc4b03`): Rolldown's dev mode builds only ESM, so the first form (an IIFE) cannot be built. Ruling R18: the ESM chunk, the lowering step that makes text for Hermes at each bundle request, dead-code-only minify, one dev notice line. N3 to N6 were proved on the new form (Tasks 3 to 7); the device facts are in `docs/plans/2026-12-10-native-dev-5e-facts.md`.
- **The device lock** (Task 1, Review 3): the lock is an `flock` on descriptor 8, held by the runner's shell and inherited by each child, so a `kill -9` of the runner leaves no child that runs with no lock; the runner has its own process group and a guard process stops the whole group when the runner ends. A held lock is a refusal with exit 75. The debug APK is `arm64-v8a` only.
- **`/message` and `/hot`** (Task 16, Review 16): the server learns the app ids from the native projects at start, so a `reload` by `/message` goes only to the sockets of the app's own `app=` (R26); the native task and the web frames are separate (the native worker), and the lowering step runs outside the lock of the engine.
- **Strictness** (Reviews 3, 7): `"use strict"` only for the ESM factories of modules; the dev text is sloppy as production is (accepted risk). A top-level `await` follows production (R25).

**Stage 1 and 2**

- Tasks 8 to 13 and 15 to 17: `Build::NativeDev` with env files (`STEP_VERSION` 14); `DevNative` with `bundle_for(client)` (atomic, higher-build cache only); `hello` has `platform`, `secret` and `fingerprint`, and the `log` frame (200 a second at most per client); the site keeps payloads and the build number by engine (R15), and the engine numbers of the web and the native engines are one sequence; the native-only files stay out of the web graph; the backend procedure serves phones, and the sync upgrade takes the origins of all the listeners.
- **The incident of Task 21:** an old build of `ferrobase dev device` accepted the bundle id `NSGlobalDomain` and wrote `RCT_jsLocation` there, to every booted simulator, also one that was not a test device. `dev device` now refuses that id, it is documented as a command that writes to every booted simulator, and `run-dev.sh` never calls it. This led to R19.
- Tasks 22 to 25: Fast Refresh and hot updates on native, with the preamble that sets `__ferrobase_refresh__` (the 5d runtime reads it lazily), and the hot style module. The runner restores the fixture from a marker file after a `kill -9`, and does not overwrite a later edit of the developer (hash check).
- `LOAD_MS` (10 s) is a product timeout for the load of a patch in the shell, and its timer ends when the load ends; `shell.load` is limited to the origin of the bundle.

**Stage 3, 4 and 5**

- Task 26 and 27: the map of the dev bundle and of each patch; `/symbolicate` selects the bundle by the peer address (R9), takes one request at a time for each platform, and reads source lines only for a file inside the app that is not hidden.
- **The LAN listener serves phones only** (the LAN review of Tasks 28 and 29): the secret gives no protection beyond the device list (the secret is in the head line of the bundle), so section 13 has the accepted risk; a web `hello` on the plain LAN listener is refused; an IPv6 link-local `--lan` address is refused; a `--device` that ends in `.0` or `.255` gets a warning.
- **The debug network overlay** (Task 30): the fixture's debug config permits clear text to each host and trusts user CAs; the release config has none; `check-debug` and `check-release` prove the iOS keys; the debug binary record holds the hash of the overlay files (R24).
- **The CA** (Task 31 and its review): the CA has `serverAuth` as its only extended key usage (R23), a CA of an older form is made again with a warning, `server_certificate` refuses a public name or address, and a start removes the temporary directories of an interrupted creation.
- **`--tls`** (Task 32 and its review): the CA is also served by the TLS listener; the `ready` line, the log and `dev trust` print the SHA-256 fingerprint of the CA, which the user compares on the phone before trust; the peer check of a TLS listener runs when it accepts the connection, before the handshake; the TLS twin of the LAN listener also serves a web client (R22).
- **`dev trust`** (Task 33 and its reviews): R19 (named devices; `--all-booted`), R20 (the `google_apis` AVD), R21 (one certificate; `ca.install.pem`; `--remove` checks first; an absolute `FERROBASE_DEV_CA_DIR`). `tests/dev_command.rs` sets `HOME` of the child to a temporary directory, so no test reads the home directory of the user. `trust-check.sh` runs the Android check on `ferrobase_e2e_google_apis` and uses the debug fingerprint for the debug binary record.

**Task 36 (after part 5c) and Task 34**

- The brief gave `debug_fingerprint(app, platform)`; the merged function has a third argument, the bytecode version. The session passes `BYTECODE_VERSION`.
- The shell read the fingerprint from the namespace of `one` (`import * as One`), which has no `Updates` member in a bundle: the `native` event of a real debug binary had no fingerprint. The shell now imports the `One` object (R27). The stand-in of the QuickJS tests has only `One.Updates`, as the bundle has.
- The merge of `main` (part 5c) changed the start line of the fixture (`at=<ms>` and `label=`); the runners' regexes follow it. The flow `start` of `run-dev.sh` has a check for the fingerprint of the `native` event (8 checks).
- S10 is `cfg(unix)` and is not built on Windows (section 22).
- The state of the checklist on real phones: written (`docs/checklists/5e-real-phones.md`), not done.

**G40 (2026-12-22)**

- A Web or Style path went to each native engine as a change, also a file that no module uses (`native-lab/notes.md`). The engine scanned it as an entry, and each platform gave a `failed` event and the red screen. Section 8, "Which paths a native engine gets", has the new rule. The flow `unused` of `run-dev.sh` proves it on a device (14 checks): a file that no module uses gives no `failed` event, and a new file repairs a failed import with no edit of the importer.
