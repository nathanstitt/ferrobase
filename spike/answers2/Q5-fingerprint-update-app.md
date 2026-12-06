yes — the fingerprint is computed in Rust from the project (bytecode version, React Native and Hermes versions, each autolinked native package with a hash of its native files, the app's native config) and becomes the binary's One.Updates `runtimeVersion`; the app reports (bytecode version, fingerprint) in the manifest path, and a server that has no bundle for that pair answers 426; on iOS and Android the app then shows "Update the app", does not crash, downloads nothing and keeps the bundle that runs.

# Q5: Fingerprint and "update the app"

## Question
What must be in the runtime fingerprint, where does the app get it at run time, and what is the wire shape of the client report and of the "update the app" refusal?

## What was done
- `spike/crates/fingerprint` (throwaway Rust program): `fingerprint --app <dir> --bytecode-version <n> [--json]`. Inputs, one sorted line each, SHA-256, first 20 hex characters:
  - the Hermes bytecode version; React Native's version; the Hermes engine version (`react-native/sdks/hermes-engine/version.properties`);
  - each autolinked native package: name, version, SHA-256 of its native files (root `*.podspec`, `ios/`, `android/` without `build`/`.cxx`/`.gradle`, `cpp/`, `common/`, `nitrogen/`). The packages: the app's dependencies and devDependencies with native code, plus the four that One links for itself (read from `one/react-native-config.cjs`, `bundledNativePackages`);
  - SHA-256 of `vite.config.ts` (One writes Info.plist and AndroidManifest values from it).
- The list matches React Native's autolinking result for the fixture (`android/build/generated/autolinking/autolinking.json`: the same 9 packages; the program also lists `react-native` itself).
- Expo's `@expo/fingerprint` 0.22.0, run once with `pnpm dlx` on the fixture (`evidence/q5-expo-fingerprint-sources.txt`): it hashes `.gitignore`, the whole `ios/` and `android/` directories (a "bare" project), `package.json` scripts, the autolinking config, and the `package.json` of each of the same 9 autolinked packages plus `react-native` (the versions, not the native file contents).
- The binaries of Q4 carry the fingerprint as their runtimeVersion (`5e9a21c0075632d98638`).
- `scripts/t6-maps-bundle.sh`: a copy of the fixture with `react-native-maps` added and a screen that imports it; its fingerprint and its bundle (both platforms, no Node) are published under that fingerprint.
- `scripts/t6-update-app.sh <platform>`: four cases, each from a clean install, asserted from the app log, the server log and a Maestro flow (`e2e/maestro/update-app.yaml`).

## Evidence
Fingerprints (`evidence/q5-fingerprint-inputs.txt`, `evidence/q5-fingerprint-fixture.json`):

| Project | Fingerprint |
|---|---|
| Fixture, One with the full Q4 launcher patch | `5e9a21c0075632d98638` (the same before and after a release build) |
| Fixture, One with the Q4 patch before its `stage()` fix | `0351b02325de91f4a17a` (a 2-line native change changes it) |
| Clean copy, no patch | `53f3c03a086b5923ce8b` |
| Same copy + `pnpm add react-native-maps@1.29.11` | `0e7ec171384f6d00e042` (one new line `native react-native-maps 1.29.11 …`) |
| Same copy, bytecode version 98 | `2e2236e3ffa23dca7120` |
A JS-only change (a new screen that imports maps) did not change it.

End to end (`evidence/q5-ios/result.txt`, `evidence/q5-android/result.txt`: `ios: pass`, `android: pass`, 21 assertions each):

| Case | Server has | Server log | App | Both platforms |
|---|---|---|---|---|
| known | bundle F for (99, binary fingerprint) | F's bundle 200 | runs F (`v1 F`) | ok |
| new-module | only the maps project's bundle (fingerprint `0e7ec…`) | `GET /hbc-99/<p>/5e9a…/manifest.json 426`, no asset | `update-app status=426`, screen "Update the app" (Maestro), no crash, v1 keeps running | ok |
| hbc-98 | only a bytecode-98 bundle (byte 8 of the file = 98) for the binary fingerprint | 426, no asset | same | ok |
| after | first F (downloaded), then only the maps bundle | 426, no asset | screen, no crash, F keeps running | ok |

The screen: `evidence/q5-ios/update-app-screen.png`, `evidence/q5-android/update-app-screen.png`.

## Where the app gets it at run time
- No list of native modules with versions exists at run time on either platform. What exists: per name, `TurboModuleRegistry.get(name)` (`react-native/Libraries/TurboModule/TurboModuleRegistry.js` 19-37); legacy module classes `RCTGetModuleClasses()` (`React/Base/RCTBridge.mm` 37); codegen `RCTModuleProviders.moduleProviders` (generated; empty map in this app); on Android the autolinking-generated `PackageList.getPackages()` (build time); Nitro `NitroModules.getAllHybridObjectNames()` (`react-native-nitro-modules/src/NitroModulesProxy.ts` 36). None has versions.
- So the fingerprint is computed when the binary is built and written as One.Updates' `runtimeVersion`: Info.plist `OneUpdatesRuntimeVersion`, the Android string `one_updates_runtime_version`, `app/build.gradle`, and the embedded-manifest script in `project.pbxproj` (4 places that `one prebuild` writes; the spike edited them in the generated projects). JS reads `One.Updates.runtimeVersion`; the bytecode version is `HermesInternal.getRuntimeProperties()['Bytecode Version']`.

## Wire shape
- One.Updates allows no header and no query on the manifest request: the URL is `<url>/<platform>/<runtimeVersion>/manifest.json` (iOS `appendingPathComponent`, `.swift` 137-147; Android string concatenation, `.kt` 131-136). A path prefix in the URL file works on both with no native change.
- Report: the app writes `<server>/hbc-<bytecode version>` as its update URL, so the manifest request is `GET /hbc-99/<platform>/<fingerprint>/manifest.json`.
- Refusal: HTTP `426` with `{"error":"update-app","bytecodeVersion":"99","fingerprint":"…","message":"…"}` when the server has no bundle for the pair; `404` when it knows the pair but has nothing published (`scripts/update-server.py`).
- One.Updates maps every non-2xx status except 404 to `E_UPDATES_CHECK "could not be reached"` (`.swift` 662-673, `.kt` 804-807), so the body never reaches JS. The app reads the same URL with plain `fetch` first; on 426 it shows a plain "Update the app" screen and keeps the bundle that runs (`fixture/lib/spike-updates.ts`, `fixture/app/index.tsx`). Decided behaviour: never crash, never download, keep the running bundle (embedded or last downloaded), show the screen.

## What was NOT checked
- React Native core files patched in place (One's `RCTTurboModule.mm` patch, Q2) are not covered: for `react-native` only the version and 3 root files are hashed.
- `vite.config.ts` as an input is coarse: a JS-only config change also changes the fingerprint.
- That the maps bundle, if sent, fails in this binary: not run here (Task 3 saw `TurboModuleRegistry.getEnforcing(...): 'RNMapsAirModule' could not be found`).
- The fingerprint on Linux.

## Consequence for 5c
- Fingerprint = runtimeVersion, computed in Rust when the binary is built; the server keys bundles by (bytecode version, fingerprint) and answers 426 for an unknown pair.
- The refusal needs a JS pre-request (as built: one extra manifest request at each start) or an upstream One change so that `check()` returns the status and the body.
- Every native change, also a Ferrobase patch of One's launchers, changes the fingerprint (seen: the 2-line `stage()` fix). That is correct, but a patch change means new store binaries.
