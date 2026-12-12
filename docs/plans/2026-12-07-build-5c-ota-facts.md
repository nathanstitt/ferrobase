# Part 5c: the facts of the spikes

The written answer of each spike task of `docs/plans/2026-12-07-build-5c-ota.md` (Tasks 3 to 8). Each row gives the
fact, `true` or `false`, the evidence (file, command, output line), the date, and who ran the device command.

## The device run (Tasks 3 to 6)

Command (one run for both platforms), run on 2026-12-09 by the implementer of Tasks 3 to 6 with the owner's
permission; iOS simulator "iPhone 17 Pro Max" (iOS 26.5), Android emulator AVD `Medium_Phone`:

```
JAVA_HOME=/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home ANDROID_HOME=$HOME/Library/Android/sdk \
  CARGO_HOME=$HOME/code/vendor/cargo e2e-native/ota-spike.sh ios android
```

The binaries have the launcher patch of Task 1 with fix round 2 (`crates/ferrobase/src/ota/one-ota-patch.lock`:
Swift `019b6f79…`, Kotlin `c2658ddb…`). Results: `e2e-native/out/ota-spike-<platform>/` (`result.txt`, the windows
in `steps/`, `server.log`, `aux.log`). The last run (run 4, 22:31 to 23:07) ended with:

```
ios: ota-spike 56 checks ok, 0 failed
android: ota-spike 56 checks ok, 0 failed
```

Earlier runs of the same day, and what they changed:

| Run | Result | Cause and fix |
|---|---|---|
| 1 | setup failed on both | The debug `ferrobase` had no Hermes compiler (environment: `tools/build-hermesc.sh`, then a build). Android: the harness checked the debug keystore before `build-binaries.sh` writes it (fixed: `prepare_binary` checks it) |
| 2 | iOS N1 FAIL, N3 throws FAIL, the run hung in N3 killed (stopped by hand) | N1: `log show` writes a backslash as `\134` (fixed: `assert-log.py oslog-decode`). N3 killed: the reader waited for the column header of `log stream`, which comes only with the first event (fixed: it waits for `Filtering the log data`). **N3 throws: the app process ended with SIGSEGV 10 ms after the launcher's rollback** (see N3) |
| 3 | iOS 55 ok, 1 failed; Android 54 ok, 2 failed | long refusal on both: the device logs cut a line near 1 KB (os_log) and 4 KB (logcat) (fixed: the fixture writes a long message in parts). Android smoke: bash's job notice of the stopped log reader was the last line of the smoke log (fixed: the reader's end is waited for) |
| 4 | 56 ok, 0 failed on each platform | |

Runs of 2026-12-10 (the implementer, owner's permission for this lane):

| Run | Result | Cause and fix |
|---|---|---|
| 5 (worklets 0.13.1, after commit 230d20f) | iOS 44 ok, 8 failed; Android 56 ok | iOS N2: the app crashed in the reload from E to A (the worklets crash of N3; crash report `Fixture-2026-12-10-010125.ips`); N3 throws, N3 again and N3 killed then started from the wrong state |
| 6 (worklets 0.14.1, reanimated 4.8.1; new fingerprints: iOS `d9ce1cfe32a79073fb43`, was `d96d929fe17c09bbca08`; Android `1698b50acd44d6419c7a`, was `5d03ca5bff9050e766a7`) | `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed`; then `e2e-native/run.sh ios`: `ios: 211 checks ok, 0 failed`, `run.sh android`: `android: 211 checks ok, 0 failed` | |

## N1: the refusal carrier — true (iOS and Android)

| | |
|---|---|
| Fact | A rejection `E_UPDATES_REFUSED: <JSON>` reaches JavaScript with the code and the whole JSON text |
| Host | Task 1 Step 5: the vectors `refusal` (11) of `crates/ferrobase-build/tests/fixture-ota/ota-vectors.json`; `tools/ota-patch-check.sh` → `swift: 342 checks of 148 vectors ok`, `kotlin: 342 checks of 148 vectors ok`. `refusalMessage` of both files gives the message that JavaScript must get |
| Device | Step `N1` (5 checks): `ios: N1 ok`, `android: N1 ok`. The app line (iOS): `[fixture-ota] error code=E_UPDATES_REFUSED message={"status":426,"body":"{\"error\": \"update-app\", \"bytecodeVersion\": \"99\", …}"}`; `refusal-json: status 426, body.error = "update-app"`; no `fetch` line; the server log has one `GET /hbc-99/ios/d96d929fe17c09bbca08/manifest.json 426` and no request below `/assets/` |
| Date, who | 2026-12-09, the implementer (owner's permission) |

## N2: the server names the bundle in the binary — true (iOS and Android)

| | |
|---|---|
| Fact | A server can name the bundle in the binary; the launcher then selects it with no download |
| Host | `python3 -I tools/ota-update-id.py <copy>` on two copies of one build output (`e2e-native/out/<platform>`): iOS `3ea717d4ce8d0ea8906162a82602dea8` twice, Android `fbc18d6b6120a5e7719a6f23db757bf5` twice (the embedded id is a function of the files) |
| Device | Step `N2` (5 checks; first window: the app runs A): `ios: N2 ok`, `android: N2 ok`. After E is published and the app starts: the start lines are `label=A`, then `label=undefined`; the last start line is `updateId=<id of E> embedded=true` (iOS `3ea717d4…`, Android `fbc18d6b…`); `fetch fetched id=<id of E>`; the server log of the window has three `manifest.json 200` (check, fetch, and the check of E) and no request below `/assets/`. Android too downloads nothing (the "files once" fallback of section 5 is not needed) |
| Date, who | 2026-12-09, the implementer (owner's permission) |

## N3: the fallback to `previous` and the refused list — true (iOS and Android)

| | |
|---|---|
| Fact | Section 10, changes 7 and 8, for a JavaScript error before the root layout, a native crash, and a kill before the proof |
| Host | Task 1 Step 5: the vectors `prune` (8) and `selection` (13) on both platforms (`tools/ota-patch-check.sh`) |
| A throw before the root layout (`N3 throws`, then `N3 again`) | Runs 3 and 4: `ios: N3 throws ok`, `android: N3 throws ok`: the start lines `label=A`, `label=T`, `label=A` in one process (3 start lines); `error code=E_UPDATES_BAD_UPDATE` with `{"id":"<id of T>"`; one `200` for T's launch file; the process runs at the end. `N3 again ok` on both: no start of T, `E_UPDATES_BAD_UPDATE` again, no request below `/assets/` |
| **The iOS crash after the rollback (run 2 of 3; root-caused 2026-12-10, fixed by react-native-worklets 0.14)** | Run 2: the launcher logged `[OneUpdates] update 5c7c4a4c… failed before first render, rolling back: …`, and 10 ms later `launchd_sim: … exited due to SIGSEGV \| sent by exc handler[12357], ran for 780ms`. The state was saved before the crash (`N3 again` of that run: A ran, T refused, no download). **Cause** (crash reports of a capture loop: 3 crashes in 20 runs with no debugger, 0 in 17 under lldb; the full run of 2026-12-10 crashed the same way in N2): `react-native-worklets` 0.13.x frees a JSI value from Hermes's finalizer thread while the old runtime is destroyed. `cleanupRuntimeAware` (`Common/cpp/worklets/SharedItems/Serializable/Serializable.h:43-45`) calls `jsi::Value::~Value` when `WorkletRuntimeRegistry` says the React Native runtime is alive; Hermes runs the `NativeState` destructor (`SerializableJSRef`) on its own thread, and the registry entry goes only when `Runtime::~Runtime` (`HadesGC::finalizeAll`) finalizes the collector on the JavaScript thread. That is a use after free (SIGSEGV at 0x0). Not in the launcher patch and not in One. **Any in-session reload can hit it** (One's `reload()` and the rollback). Fixed upstream in 0.14.x: `cleanupRuntimeAware` reads `RNRuntimeStatus`, which `WorkletsModule invalidate` sets dead before the runtime is destroyed. The fixture now has `react-native-worklets` ~0.14.1 and `react-native-reanimated` ~4.8.1 (4.7 accepts only 0.13): the same capture loop gave 0 crashes in 20 rollbacks and 20 reloads (E to A). See `task-5-report.md`, "iOS rollback crash" and "Worklets 0.14" |
| A kill before the proof (`N3 killed`) | `ios: N3 killed ok`, `android: N3 killed ok` (runs 3 and 4): one `[fixture] hang` line (the runner ended the app on that line of a live reader of the device log); after the next start the last start line is `label=A` and the app has `E_UPDATES_BAD_UPDATE` `{"id":"<id of H>","reason":"the app stopped before the …`; one `200` for H's launch file; the process runs |
| A native crash | Not run as a step; same code path as the kill (plan Decision 9: `launching` set, the process gone). Run 2 above is in fact such a crash (SIGSEGV before the proof), and the next start fell back and refused the update |
| Date, who | 2026-12-09, the implementer (owner's permission) |

## N6: the launch proof on a device — true (iOS and Android)

| | |
|---|---|
| Fact | The bundle of `build-native` calls One's launch proof when updates are on |
| Host | Section 21 (S0) again on the branch with the patched One: `target/debug/ferrobase build-native --app e2e-native/fixture --platform ios --out <dir> --plain-js --no-minify`, then `grep -c markLaunchSuccessful <dir>/bundle.js` → `4` on the Mac; the same command on Linux (`buri-run`, 2026-12-10) → `4` |
| Device | Step `N6` (4 checks): `ios: N6 ok`, `android: N6 ok`. The step installs the copy clean, so A has no proven launch before it; the first window (a precondition) has `fetch fetched id=<id of A>`, `reload`, the start line of A and the mark line `[fixture] mark 1` (the root layout committed), and one `200` for A's launch file. After the runner ends the app and starts it: one start line, `updateId=<id of A> embedded=false … label=A`; `check none`; no `E_UPDATES_BAD_UPDATE`. The negative control is `N3 killed`: an update with no proof is refused at the next start |
| Date, who | 2026-12-09, the implementer (owner's permission) |

## Extra device proofs of the launcher patch (Task 1, fix rounds 1 and 2) — true (iOS and Android)

Run 4, both platforms `ok`. Each is a step of `e2e-native/ota-spike.sh` with its own proof line.

| Proof | Step and evidence |
|---|---|
| iOS `URLSession.bytes` with a real 2xx answer | Each manifest of N2, N3, N6, rollback and two fetches is read by this code (for example N2: three `manifest.json 200` in the window, and the app used the manifest's id) |
| A long refusal body (iOS `URLSession.bytes`, Android `errorStream`) | `long refusal`: the second server (`e2e-native/lib/ota-spike-aux.py`) answers 426 with a body that never ends (`xy`, then `€` again and again). `refusal-body: status 426, the body is 4094 bytes (want the 4094 bytes of expected-refusal-body.txt)` on both: the first 4096 bytes, less the `€` that byte 4096 cuts. The server log has `426 begin`, then `426 closed sent=<n>`: the app closed the connection (iOS `sent=4128704`, Android `sent=1834979`: the bytes that the socket buffers took before the close) and the update flow ended. A launcher that waited for the whole body would never end |
| Rollback of a staged update | `rollback` (5 checks): the app runs A; a fetch stages B (`fetch fetched id=<B>`, `reload skipped`, one `200` for B's launch file); the server names A again; a check in the same JS context gives `check none`; the next cold start has one start line, `updateId=<A> embedded=false … label=A`; no error; no request below `/assets/` |
| Two concurrent fetches of one id | `two fetches` (5 checks): the second server holds each request for C's launch file until two have come (`barrier … released after 2 requests`); two `200` for C's launch file; two `fetch fetched id=<C>`; then `reload`, the start line of C, `check none`; no error |

## N4: the fingerprint on Linux and on macOS — true on macOS arm64 and Linux x86_64; three CI targets: after the push

| | |
|---|---|
| Fact | `ferrobase fingerprint` of `e2e-native/fixture` gives the same value on macOS and on Linux, for iOS and Android |
| Command | `cargo test -p ferrobase --test fixture_numbers the_fixture_prints_its_fingerprints -- --ignored --nocapture` (`crates/ferrobase/tests/fixture_numbers.rs`; also in release, as the CI step `fixture-numbers` runs it), on the Mac and on the Linux machine (`buri-run`), each after `pnpm install --frozen-lockfile` in `e2e-native/fixture` |
| First result: false | Mac: iOS `d9ce1cfe32a79073fb43`, Android `1698b50acd44d6419c7a`; Linux: iOS `d1f5d65821b1f19d0103`, Android `0c1acebbd85af405b1a2`. The `fixtureInput` lines that differed: `native react-native-reanimated 4.8.1 <hash>` and `native react-native-worklets 0.14.1 <hash>`, on both platforms. The files of the two packages were byte-equal on the two hosts |
| Cause | Both packages keep their shared C++ in `Common/`. The fingerprint looked up `root.join("common")`: APFS ignores case, so on the Mac it found `Common/` and hashed its files as `common/…`; on Linux it found nothing. Smallest input: a package with one file `Common/shared.cpp` (test `a_native_directory_is_found_in_any_case_with_its_name_on_the_disk` in `crates/ferrobase-build/tests/fingerprint.rs`: RED on the Mac, because `Common` and `common` gave one value, and RED on Linux, because the file was not counted) |
| Fix | `fingerprint.rs` reads the package root and takes each native directory whose name matches in any case, with its name on the disk (`native_dirs`). `Common/` is now an input on each host, named `Common/…` |
| Result | Mac (arm64) and Linux (x86_64), debug and release: `fixtureFingerprint ios a988eb0980a2b7239a94`, `fixtureFingerprint android a9633b163ea6e658e581`; the 35 `fixtureInput` lines are equal |
| Three CI targets | After the push: the job `fixture-id-agree` compares the `fixtureFingerprint` lines of macOS arm64, Linux x86_64 and Linux arm64 and fails when they differ |
| Effect | The fingerprints of the fixture changed (iOS `d9ce1cfe…` → `a988eb09…`, Android `1698b50a…` → `a9633b16…`): the device binaries in `e2e-native/bin` are stale; `e2e-native/build-binaries.sh ios` and `android` build them again |
| Date, who | 2026-12-10, the implementer of Tasks 7 and 8 |
| Then: the input set (commit "Fingerprint: …") | The fingerprint now hashes every native source directory (`apple/`, `shared/`, and React Native's `React/`, `ReactApple/`, `Libraries/`, `ReactAndroid/`, `ReactCommon/` were missing) and build files at any depth, and each fixed name is looked up with the case of the name on the disk. New values, equal on the Mac and on Linux: `fixtureFingerprint ios 3f75717d26e6df1e0704`, `fixtureFingerprint android 43d9302f58e056521720` (the example app too: iOS `e7758605a488e0482ac7`, Android `59785abfbbcdddd7d1f3`). The device binaries were built again with these values (`e2e-native/build-binaries.sh ios` and `android`); then `e2e-native/ota-spike.sh ios android` ended with `ios: ota-spike 56 checks ok, 0 failed` and `android: ota-spike 56 checks ok, 0 failed` |
| Then: codegen and `build/` (commit d81d867) | The codegen specs (`codegenConfig.jsSrcsDir`) are inputs; `build/` is skipped only at the package root or in a native directory. Mac = Linux: iOS `3cc2bb6928b2ce2837e5`, Android `8353807edc920bd3e6bf`; binaries built again; `ota-spike.sh`: 56 ok on each platform |
| Then: the review round (commit "Fingerprint review: …") | Each native source and build file of a package is an input wherever it is (by extension), with the JSON and properties files beside them, the `codegenConfig` object, links followed; editor files skipped; the app's `react-native.config.*` is an input. The first run of this change gave other values on Linux than on the Mac: the files were hashed in the order of the directory read (APFS sorts, ext4 and tmpfs do not); they are now sorted (test `the_order_of_a_directory_read_does_not_change_it`, RED on Linux without the sort). Mac = Linux: `fixtureFingerprint ios d5be003ab42da842367c`, `fixtureFingerprint android bd842f7260697498e51d` (example: iOS `0fd9673bdcdb19e9d3be`, Android `53b8910e83bb3a46909d`). Binaries built again (iOS `updateId=9224f3b76acc26c2bd3f10603451ef4b`, Android `updateId=3426a1743ed6b32b4ba739e98403532e`); `ota-spike.sh ios android`: `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed` (after `build-binaries.sh` got `--no-daemon`: a Gradle daemon kept from earlier builds ran out of heap) |
| Then: review round 2 (commit "Fingerprint review 2: each file …") | Each file of a native package is an input unless a deny list names it (JavaScript and TypeScript sources and maps except codegen specs, `package.json`, Markdown, licence text; `node_modules`, build output, `DerivedData`, hidden, editor and patch copies). Mac = Linux, each input line equal: `fixtureFingerprint ios 2815732ff38ac48b0a37`, `fixtureFingerprint android 1fdc178aa05065b25498` (example: iOS `b3cefa1bab042120b1bd`, Android `f8141e1254d4428fccdb`). Binaries built again (iOS embedded `updateId=cfcf6e039739f676be5455b2b75fe4ed`, Android `updateId=8e551a4b25c963b3e8a2aa2100c06d42`); `ota-spike.sh`: `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed` |
| Then: review 10 fixes (commits "Review 10 fixes: …") | Codegen sources also from `codegenConfig.libraries[].jsSrcsDir` (React Native's own form: its `src/`, 200 files, is now an iOS input; React Native has no Android build file, so it is no Android input), and the package root when no `jsSrcsDir` is given; `README*` and `CHANGELOG*` denied; linked directories read under the link's path. Mac = Linux, each input line equal: `fixtureFingerprint ios ef8284792db1dfb19427`, `fixtureFingerprint android 1fdc178aa05065b25498` (unchanged) (example: iOS `651f639f46413da7479f`, Android `f8141e1254d4428fccdb`). iOS binary built again (embedded `updateId=8a3e90da453512e790f994be77e23e34`); `ota-spike.sh ios`: `ios: ota-spike 56 checks ok, 0 failed`. Android: value unchanged, not run again |
| Then: Task 20a (commits "build: One's member rewrite …", "build: One's iOS link set in the fingerprint") | One's iOS link set is a line of the iOS fingerprint: the binary's from the committed `e2e-native/fixture/ios/one-link-set.json` (`{"groups":["maps"],"frameworks":[]}`, as One's prebuild wrote it), an update's from its bundle (a port of One's analysis and member rewrite; the iOS bundle no longer holds One's object). `fixtureFingerprint ios ace7aaa4480f70cd1f74` (new), `fixtureFingerprint android 1fdc178aa05065b25498` (unchanged: Android has no link set and no rewrite). Both binaries built again: in the iOS build, `one prebuild` wrote the committed file again, and the set that the Release pod compiled (One.release.xcconfig, OneSDKBindings) equals the bundle's set; the app holds the record `ferrobase-link-set.json`. iOS `bundleId=376513e6800aaf698874 updateId=133fa9d0d339f3d57aab88e8b485dc16`; Android `bundleId=e0cd13ec2de794a0f105 updateId=8e551a4b25c963b3e8a2aa2100c06d42` (unchanged). `ota-spike.sh ios android`: `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed` |
| Then: review 20a fixes (commits "Review 20a fixes: …") | The patch of One also changes One's link-set analysis (spec section 10, change 11), and the patch is an input of both platforms, so both values change. Mac only (Linux machine unreachable): `fixtureFingerprint ios 21c1cd6d28003fd993a7`, `fixtureFingerprint android 6638be44fd3fa7bef17d`; the Linux equality is for the `fixture-id-agree` CI job. Both binaries built again: in the iOS build `one prebuild` (with the patched analysis) wrote the committed `ios/one-link-set.json` again, and the compiled set equals the bundle's set. iOS `bundleId=bf73d004011d86f08c18 updateId=209cb541b8d3b5c46b8fd69b0491ccec`; Android `bundleId=4db0f2ff937cdb737129 updateId=f1f3f5cdbe9be22a28b32c4900e1474b`. `ota-spike.sh ios android`: `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed` |
| Then: review 12 fixes (commits "Review 12 fixes: …") | The link-set analysis of the patch has a closed list of safe uses (spec section 10, change 11); the patch is an input of both platforms, so both values change. Mac only: `fixtureFingerprint ios 50700197554370b046f0`, `fixtureFingerprint android ead574082943f7ae8c51`. Both binaries built again; `one prebuild` (with the new analysis) wrote the committed `ios/one-link-set.json` again, and the compiled set equals the bundle's set. iOS `bundleId=7a6e40d5135e5e084ace updateId=179ec901ca929d383d6794ef6828b5b4`; Android `bundleId=f3afd9368cac38afc1df updateId=95a3f12d1f687c0e3e024c00e8b0e144`. `ota-spike.sh ios android`: `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed` |
| Then: review 13 fixes (commits "Review 13 fixes: …") | Tighter safe places of the analysis, and ruling (b): a static read of a member that One's member rewrite resolves is safe (`resolves`, from the member table of `oneNativeMembers`; the patch now changes eleven files). With catalog names only, `One.Updates` and `One.FileSystem` of the fixture were `all`, and the iOS build failed (`one prebuild` wrote every group, not the committed file). The patch is an input of both platforms, so both values change. Mac only: `fixtureFingerprint ios 38a3e7169961b9d22716`, `fixtureFingerprint android 1e753625352df945c9f0`. Both binaries built again; `one prebuild` wrote the committed `ios/one-link-set.json` (`{"groups":["maps"],"frameworks":[]}`) again, and the compiled set equals the bundle's set. iOS `bundleId=34acba3f0415a6a4cd03 updateId=fb64ef8c9b2fbd8f51e496ea996fcc3d`; Android `bundleId=0adf4bd40e2fd1055f6a updateId=cb2b9b08482358ea006f1698e102e4d7`. `ota-spike.sh ios android`: `ios: ota-spike 56 checks ok, 0 failed`, `android: ota-spike 56 checks ok, 0 failed` |

## N5: the bytecode of the fixture on Linux and on macOS — byte-equal on macOS arm64 and Linux x86_64; three CI targets: after the push

| | |
|---|---|
| Fact | The Hermes bytecode build of `e2e-native/fixture` (with the fingerprint of N4) is byte-equal on the server's machine and on the Mac that built the binary |
| Command | The CI step `fixture-numbers` as it is in `.github/workflows/ci.yml`: `cargo test --release -p ferrobase --test fixture_numbers -- --ignored --nocapture` (test `the_fixture_prints_its_bytecode_hashes`), on the Mac and on the Linux machine (`buri-run`); then the lines of the job `fixture-id-agree` on the two `fixture-ids.txt` files (with 2 files, not 3) |
| Linux (x86_64) | With the fingerprints of the input-set change (`3f75717d…`, `43d9302f…`): `fixtureBundleId ios 8cffdd28b1a861af4a00`, `fixtureBundleId android 5c0e20f56d5cf75749ab` (the ids of the rebuilt device binaries); the hashes below did not change. Before it (fingerprints `a988eb09…`, `a9633b16…`): `fixtureBundleId ios 67dd03211e570d868167`, `fixtureHbcSha256 ios 97d12091d8425fc7821df6c1cb4ed5dc8978604aaca989c037ea42c2e1dcc61e`, `fixtureFilesSha256 ios 7057d01e4e34cb16185a4e2ed85d27d1668a9acccc2633bbdb2afeb89e1d9a58`; `fixtureBundleId android 76965d919dd3ec102065`, `fixtureHbcSha256 android 2904514f6190aab5743a6d00ece0db98f2ed4a3903fbb2ddc722517019b741c5`, `fixtureFilesSha256 android 068ea3f08edc6bb37c16dc2e0d1a1fe65b47da7f3462121e1f0dc2a23f4a3b2d` |
| macOS (arm64) | The same six values, in both runs. The comparison printed `the fixture bytecode is byte-equal on the three targets` (for the two hosts) |
| Three CI targets | After the push: the job `fixture-id-agree` fails when a `fixtureBundleId` differs, and prints whether the `fixtureHbcSha256` lines are equal. The owner adds the line of the first CI run here |
| If CI shows other bytecode | Each phone then downloads the bundle one time after an install (spec section 5). No design change; the owner accepts that or asks for the cause |
| Date, who | 2026-12-10, the implementer of Tasks 7 and 8 |
| The source hash in the header (review of Task 11) | A Hermes bytecode file of version 99 (`hermes-v260318099.0.4`) holds at bytes 12 to 31 the SHA-1 of the JavaScript that `hermesc` compiled. A build uses a known bytecode file (Task 10, `KnownBytecode`) only when those bytes are the SHA-1 of its own plain JavaScript, so the file of another bundle is never used under a wrong bundle id. Proof: `crates/ferrobase-build/tests/fingerprint_review11.rs`, `the_bytecode_header_holds_the_sha1_of_its_javascript` (a real `hermesc` build and a plain JavaScript build of one app: the bytes equal the SHA-1 of `bundle.js`), on Linux x86_64 |

## Task 20: the flow `ota` and the launcher with no URL (2026-12-11)

Run on 2026-12-11 by the implementer of Task 20 with the owner's permission, under the device lock; iOS simulator
"iPhone 17 Pro Max" (iOS 26.5), Android emulator AVD `Medium_Phone`.

| Item | Evidence |
|---|---|
| The launcher with no URL starts the embedded bundle and clears its selection (ruling after Task 19; commit "Task 19 follow-up: …") | Lock: Swift `a9e67a00…`, Kotlin `29204c65…`; `tools/ota-patch-check.sh`: `swift: 357 checks of 151 vectors ok`, `kotlin: 357 checks of 151 vectors ok`. Device: steps `ota-disconnect` and `ota-reset` of `run.sh <platform> ota` (B runs, `disconnectUpdates`, a restart starts E with `embedded=true`) |
| New fixture fingerprints (the patch is an input) | `ios 900e7f37c6313bb2a86a`, `android 536fe16c3549611346dc` (Mac). `build-binaries.sh`: iOS `bundleId=005e6be47325522d2ff6 updateId=fb7052451c8c044d3922dd2067242c3c`; Android `bundleId=e65784255707be863ab6 updateId=7e7ef577f43d733d0d2508e70abab888` |
| `ota embed` after the binary build gave another fingerprint (One's prebuild patches React Native's `RCTTurboModule.mm` in node_modules) | Fixed: a patched file counts with its `.vxrn.original` bytes (commit "fingerprint: …"; test `a_prebuild_patch_of_a_native_file_does_not_change_it`). The value of a clean install did not change |
| `run.sh <platform> ota`, three runs each | `ios: 145 checks ok, 0 failed` (3 times), `android: 145 checks ok, 0 failed` (3 times); each `a whole ota run: 18 steps and 144 checks` |
| Step `ota-damaged`: the fallback after a damaged launch file is `previous` (C), not the embedded bundle | Spec section 10, change 7; the device runs show `order C, A` on both platforms |

## Task 21: after the merge of main and the fixes of review 20 (2026-12-11)

Run on 2026-12-11 by the implementer of Task 21, under the device lock; iOS simulator "iPhone 17 Pro Max"
(iOS 26.5), Android emulator AVD `Medium_Phone`.

| Item | Evidence |
|---|---|
| The merge of main adds op-sqlite to the fixture, and the patch changes (`keepsFetch`): new fingerprints | Lock: Swift `1251a204…`, Kotlin `8dfab240…`; `tools/ota-patch-check.sh`: `swift: 361 checks of 155 vectors ok`, `kotlin: 361 checks of 155 vectors ok`. `build-binaries.sh ios`: `runtimeVersion=a1e119fb5694060911f7 bundleId=00137a895646aa7f9eee updateId=6452f66ec5981d01462db6a818bb167e`; `build-binaries.sh android`: `runtimeVersion=667b3845b8e22e075931 bundleId=aa577c77cc90d583a0f1 updateId=50d2f1333cbd7f931719fab727605d30` |
| The table of prebuild originals (`one-dep-patches-published.lock`) is right for One 2.24.0 | `ota embed` in `build-binaries.sh ios` ran after `one prebuild` patched `RCTTurboModule.mm`, and gave the binary's own fingerprint: the original is the published file (`88665e99…`, also the file of the npm tarball `react-native-0.88.0.tgz`, whose sha512 is the integrity of the lockfile) and the patched file is vxrn's patch (`9a6f11dc…`) |
| `run.sh ios` | `ios: 247 checks ok, 0 failed` (`a whole run: 28 steps and 246 checks`) |
| `run.sh ios ota` | `ios: 156 checks ok, 0 failed` (`a whole ota run: 19 steps and 155 checks`); `ota-reconnect`: `order E, A`, `fetch fetched id=<A>`, one `200` for A's launch file; `ota-disconnect` and `ota-reset`: one `404` of the probe path and no request with the fingerprint |
| `run.sh android` | `android: 247 checks ok, 0 failed` (`a whole run: 28 steps and 246 checks`) |
| `run.sh android ota` | `android: 156 checks ok, 0 failed` (`a whole ota run: 19 steps and 155 checks`); `ota-reconnect`: `order E, A`, the fetch of A, one `200` for A's launch file |
| Not run | The mutation "delete `state.selected = kept.selected`" of the launch glue on a device (a mutated binary of each platform); a host run of the glue (it calls Nitro, the state file and Android's `Context`, which the host harness only type-checks) |

## The fix pass after the final review (2026-12-11)

Run on 2026-12-11 under the device lock; iOS simulator "iPhone 17 Pro Max" (iOS 26.5), Android emulator AVD
`Medium_Phone`; "Dev iPhone" not touched.

| Item | Evidence |
|---|---|
| The patch moves the glue into the pure block (S1, S2, S5): new fingerprints | Lock: Swift `2db2b550…`, Kotlin `4842d2a3…`; `tools/ota-patch-check.sh`: `swift: 433 checks of 201 vectors ok`, `kotlin: 433 checks of 201 vectors ok`. The mutation "pass the manifest's own `runtimeVersion`" fails on both (`served vector "other-runtime": got "ok"`). `build-binaries.sh ios`: `runtimeVersion=faf5111b832cbe032131 bundleId=bb9a8f95f19a50496338 updateId=ad8e49747998ba3f96ce4a586c59ab11`; `build-binaries.sh android`: `runtimeVersion=d27b2967a2c8dbb9e795 bundleId=e72b6e5091a747d571e9 updateId=f96e4838e0f1e26b28e802feddb5e34b` |
| `run.sh ios`, `run.sh android` | `247 checks ok, 0 failed` on each |
| `run.sh ios ota`, `run.sh android ota` | `156 checks ok, 0 failed` on each (`a whole ota run: 19 steps and 155 checks`). `ota-throws`, `ota-again` and `ota-killed` are `offline code=E_UPDATES_BAD_UPDATE usable=true` (S1: E is the last current pair). S3 has A in the channel `elsewhere` only (S10: a server with no native flag and no line does not reserve `/ota/v1`) |

## Concerns

- iOS: an in-session reload with `react-native-worklets` 0.13.x can crash the app (N3). Fixed in the fixture by 0.14.1; an app with OTA updates needs 0.14 or later (plan Task 16 warning `worklets_reload_crash`, Task 21 README).
- Ferrobase's worklets transform (`swc_react_native_worklets` 0.4.1, the newest) gives the same output for 0.13.1 and 0.14.1 (both use its "current" rules), and the 0.14 runtime runs it (the device runs). It does not have the new automatic workletization of the 0.14 Babel plugin (for example `createWorkletRuntime({ initializer })`, the config functions of `withTiming`'s `easing`, `useHandler`, `SharedTransition` methods): app code that depends on these with no `'worklet'` directive is not workletized.
- iOS `log stream` and `N3 killed` waits: fixed (commit 230d20f). Each wait on the live device log ends on an event (the line, the end of the reader, a stop line, or the device's line for the end of the app's process) or else on a hang guard of 120 s, with a failure line that names the line that did not come.
