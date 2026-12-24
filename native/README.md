# @ferrobase/native

The native modules of Ferrobase for Android and iOS. Each module is a Nitro hybrid object (Nitro 0.37.1, the version that One 2.24.0 bundles). An app adds this package next to `@ferrobase/client`. The JS API is in `@ferrobase/client` (`@ferrobase/client/files`; see "Native modules" in `../README.md`).

The modules:

| Module | What it does |
|---|---|
| `FerrobaseDownload` | A foreground download (GET) to a file below the cache or the documents directory of the app (Android: `cacheDir` and `filesDir`). Our code follows the redirects; no cookies |
| `FerrobaseSave` | The system save dialog for a file below the cache or the documents directory of the app (Android: "create document"; iOS: the document picker for export) |

## Layout

| Path | What it holds |
|---|---|
| `src/specs/<Name>.nitro.ts` | The Nitro spec of each module |
| `src/index.ts` | The typed getters of the hybrid objects |
| `nitrogen/generated/` | The output of nitrogen. It is committed. Do not edit it |
| `android/` | The Gradle and CMake files, `cpp-adapter.cpp`, `FerrobaseNativePackage.kt` and the Kotlin code of each module (package `com.margelo.nitro.ferrobase`) |
| `ios/` | The Swift code of each module |
| `FerrobaseNative.podspec` | The pod. Autolinking finds it at the package root |
| `nitro.json` | The nitrogen configuration: the namespaces and one autolinking entry for each module |
| `codegen/` | nitrogen and the Nitro types, with their own lockfile. No app uses this directory |
| `scripts/check-nitro.mjs` | The Nitro version rule |
| `scripts/new-module.mjs` | The generator of a module, and the check of `nitrogen/generated` |

## Add a module

Do these commands at the root of the repository. The paths of `--package` and `--app` are relative to the root.

1. Install the packages of the code generator and of the app. The generator checks the Nitro version rule against the app (`e2e-native/fixture` by default; `--app <dir>` gives another app):

   ```sh
   (cd native/codegen && pnpm install --frozen-lockfile)
   (cd e2e-native/fixture && pnpm install --frozen-lockfile)
   ```

2. Generate the module. The name is PascalCase ASCII, 2-40 letters and digits, and starts with a capital letter. A name that exists, a reserved name (for example `Promise` or `Map`) and a name that starts with `Hybrid` are refused:

   ```sh
   pnpm --dir native run new-module <Name> [--package <dir>] [--app <dir>]
   ```

   The generator writes the spec (`src/specs/<Name>.nitro.ts`), the Kotlin and Swift stubs, the `nitro.json` entry, the getter in `src/index.ts`, a fixture page (`e2e-native/fixture/app/<kebab-name>.tsx`) that calls the getter and a Maestro flow stub (`e2e-native/maestro/<kebab-name>.yaml`; `FerrobaseSave` gives `ferrobase-save`). Then it runs nitrogen. Each method of a stub rejects with `Unsupported`. When a step fails, it writes nothing. The templates are in `tools/native-module-templates/`. A module that needs a permission, an entitlement or an `Info.plist` key goes in its own package: give `--package <dir>`.

3. Write the API in the spec. Then write `nitrogen/generated` again. The command checks the Nitro version rule first:

   ```sh
   pnpm --dir native run new-module --regenerate [--package <dir>] [--app <dir>]
   ```

   A change of the API of a spec adds 1 to `apiVersion`, in the spec, in the Kotlin and Swift code and in `src/index.ts`.

4. Write the Kotlin and the Swift code. Put the pure rules (no Android, OkHttp or UIKit import) in a `<Name>Rules.kt` and a `<Name>Rules.swift` file, and test them in `android/rules-test/` and `ios/rules-test/` (see "Tests").

5. Write the typed JS API in `@ferrobase/client` by hand. The generator writes no client file. Use `client/src/files.native.ts` as the example: a native file, a web file, an entry in the `exports` map of `client/package.json`, and a tsconfig that checks the native file against this package (`e2e-native/fixture/tsconfig.files.json`). Change the fixture page and the flow to call that API. Then check that `nitrogen/generated` is the same as a fresh nitrogen run (CI does this):

   ```sh
   pnpm --dir native run new-module --check [--package <dir>]
   ```

## The Nitro version rule

An app has one Nitro: the copy that One bundles. One 2.24.0 has `react-native-nitro-modules` 0.37.1. The Nitro of this package (the exact peer version), of `codegen/` (`nitrogen` and `react-native-nitro-modules`, exact versions) and of the app must be the same version. When One changes its Nitro version, change all these versions together. A second copy of Nitro in an app can give the Nitro error "Nitro was installed twice", and its native part is a second Gradle project and pod.

The generator runs the rule first. CI runs it against `e2e-native/fixture`, and `e2e-native/build-binaries.sh` runs it before each native build. To check an app, do this command at the root of the repository:

```sh
node native/scripts/check-nitro.mjs --app <app dir>
```

The command fails, and names each file and version, when:

- the versions in `package.json` (peer), `codegen/package.json`, `codegen/pnpm-lock.yaml`, the `package.json` of One and the installed Nitro are not all the same;
- the app tree has more than one copy of `react-native-nitro-modules`;
- `native/node_modules` exists, or a copy of `react-native-nitro-modules` is under `native/` outside `codegen/`.

Do not install packages in `native/`. The native resolver looks for a package upward from the real path of the importer first, so a `native/node_modules` would give the app a second Nitro. nitrogen and the Nitro types are in `codegen/` only. `codegen/` is a sibling of `src/`, not an ancestor, so no bundle resolves a module from it. Install them in `codegen/` only:

```sh
cd native/codegen && pnpm install --frozen-lockfile
```

`native/pnpm-workspace.yaml` sets `verifyDepsBeforeRun: false`, so that `pnpm --dir native run` installs nothing in `native/`.

## Tests

```sh
node --test native/scripts/
```

The pure rules of the Kotlin modules (`android/src/main/java/**/*Rules.kt`, with no Android or OkHttp import) have JVM unit tests in `android/rules-test/`. They need JDK 17 and Gradle, not the Android SDK:

```sh
gradle -p native/android/rules-test test
```

The pure rules of the Swift modules (`ios/**/*Rules.swift`, Foundation only) have tests in `ios/rules-test/`. They need only `swiftc` (the Xcode command line tools), not an Xcode project:

```sh
native/ios/rules-test/run.sh
```

## Licence

This package is MIT, as the repository (`../LICENSE`). `package.json` and `codegen/package.json` declare `"license": "MIT"`.

Nitro (`react-native-nitro-modules`) and its code generator `nitrogen` are MIT, by Marc Rousavy (Margelo). An app gets Nitro from One; `codegen/` uses `nitrogen` and the Nitro types at build time only. The files in `nitrogen/generated/` are the output of nitrogen. They keep the header that nitrogen writes (with "Copyright © Marc Rousavy @ Margelo"). No code is copied from One or from Nitro.
