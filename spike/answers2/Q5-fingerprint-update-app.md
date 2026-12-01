partly: stopped early — the fingerprint is computed in Rust from the project and changes when a native dependency or the bytecode version changes; the report and refusal are built (client, server, script) but the end-to-end run on the devices was NOT done.

# Q5: Fingerprint and "update the app"

## Question
What must be in the runtime fingerprint, where does the app get it at run time, and what is the wire shape of the client report and of the "update the app" refusal?

## What was done
- `spike/crates/fingerprint` (throwaway Rust program): `fingerprint --app <dir> --bytecode-version <n> [--json]`. Inputs, one sorted line each, SHA-256, first 20 hex characters:
  - the Hermes bytecode version; React Native's version; the Hermes engine version (`react-native/sdks/hermes-engine/version.properties`);
  - each autolinked native package: name, version, SHA-256 of its native files (root `*.podspec`, `ios/`, `android/` without `build`/`.cxx`/`.gradle`, `cpp/`, `common/`, `nitrogen/`). The packages: the app's dependencies and devDependencies with native code, plus the four that One links for itself (read from `one/react-native-config.cjs`, `bundledNativePackages`);
  - SHA-256 of `vite.config.ts` (One writes Info.plist and AndroidManifest values from it).
- The list matches React Native's autolinking result for the fixture (`android/build/generated/autolinking/autolinking.json`: the same 9 packages; the program also lists `react-native` itself).
- Expo's `@expo/fingerprint` 0.22.0, run once with `pnpm dlx` on the fixture (`evidence/q5-expo-fingerprint-sources.txt`): it hashes `.gitignore`, the whole `ios/` and `android/` directories (a "bare" project), `package.json` scripts, the autolinking config, and the `package.json` of each of the same 9 autolinked packages plus `react-native` (version, not native file contents).

## Evidence (`evidence/q5-fingerprint-inputs.txt`, `evidence/q5-fingerprint-fixture.json`)
| Project | Fingerprint |
|---|---|
| Fixture, One with the Q4 launcher patch | `0351b02325de91f4a17a` (the same before and after a release build) |
| Clean copy, no patch | `53f3c03a086b5923ce8b` (a native patch changes it) |
| Same copy + `pnpm add react-native-maps@1.29.11` | `0e7ec171384f6d00e042` (one new line `native react-native-maps 1.29.11 …`) |
| Same copy, bytecode version 98 | `2e2236e3ffa23dca7120` |
A JS-only change (a new screen that imports maps) did not change it.

## Where the app gets it at run time
- No list of native modules with versions exists at run time on either platform. What exists: per name, `TurboModuleRegistry.get(name)` (`react-native/Libraries/TurboModule/TurboModuleRegistry.js` 19-37); legacy module classes `RCTGetModuleClasses()` (`React/Base/RCTBridge.mm` 37); codegen `RCTModuleProviders.moduleProviders` (generated; empty map in this app); on Android the autolinking-generated `PackageList.getPackages()` (build time); Nitro `NitroModules.getAllHybridObjectNames()` (`react-native-nitro-modules/src/NitroModulesProxy.ts` 36). None has versions.
- Decision: compute the fingerprint at binary build time and write it as One.Updates' `runtimeVersion` (Info.plist `OneUpdatesRuntimeVersion`, Android string `one_updates_runtime_version`, `app/build.gradle`, and the embedded-manifest script in `project.pbxproj`: 4 places that `one prebuild` writes). JS reads `One.Updates.runtimeVersion`; the bytecode version is `HermesInternal.getRuntimeProperties()['Bytecode Version']`. The Q4 binaries were built this way.

## Wire shape (built, not proved on a device)
- One.Updates allows no header and no query on the manifest request: the URL is `<url>/<platform>/<runtimeVersion>/manifest.json` (iOS `appendingPathComponent`, `.swift` 144-154; Android string concatenation, `.kt` 139-144). A path prefix in the URL file works on both with no native change.
- Report: the app writes `<server>/hbc-<bytecode version>` as its update URL, so the manifest request is `GET /hbc-99/<platform>/<fingerprint>/manifest.json`.
- Refusal: `426` with `{"error":"update-app","bytecodeVersion":"99","fingerprint":"…","message":"…"}` when the server has no bundle for the pair; `404` when it knows the pair but has nothing published (`scripts/update-server.py`; checked with curl).
- One.Updates maps every non-2xx except 404 to `E_UPDATES_CHECK "could not be reached"` (`.swift` 669-680, `.kt` 812-815), so the body never reaches JS. The app reads the same URL with plain `fetch` first; on 426 it shows a plain "Update the app" screen and keeps the bundle that runs (`fixture/lib/spike-updates.ts`, `fixture/app/index.tsx`). Decided behaviour: never crash, never download, keep the running bundle (embedded or last downloaded).

## What was NOT checked (time stopped)
- The end-to-end run: `scripts/t6-update-app.sh` (cases known, new-module, hbc-98, after) with `e2e/maestro/update-app.yaml` and the maps bundle from `scripts/t6-maps-bundle.sh` (published, both platforms, fingerprint `0e7ec171384f6d00e042`). Not run on either device.
- Files of React Native core patched in place (One's `RCTTurboModule.mm` patch, Q2) are not covered: for `react-native` only the version and 3 root files are hashed.
- `vite.config.ts` as an input is coarse: a JS-only config change also changes the fingerprint.

## Consequence for 5c
- Fingerprint = runtimeVersion, computed in Rust at binary build; the server keys bundles by (bytecode version, fingerprint).
- The refusal needs either a JS pre-request (as built) or an upstream One change so that `check()` returns the status and body.
