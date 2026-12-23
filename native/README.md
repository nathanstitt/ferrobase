# @ferrobase/native

The native modules of Ferrobase for Android and iOS. Each module is a Nitro hybrid object (Nitro 0.37.1, the version that One 2.24.0 bundles). An app adds this package next to `@ferrobase/client`. The JS API is in `@ferrobase/client`.

The modules:

| Module | What it does |
|---|---|
| `FerrobaseDownload` | A foreground download (GET) to a file below the cache or the documents directory of the app (Android: `cacheDir` and `filesDir`). Our code follows the redirects; no cookies |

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

Do this command at the root of the repository. The name is PascalCase ASCII, 2-40 characters:

```sh
pnpm --dir native run new-module <Name> [--package <dir>] [--app <dir>]
```

The generator runs the Nitro version rule first, against the app (`e2e-native/fixture` by default; install its packages first with `pnpm install --frozen-lockfile`). Then it writes the spec, the Kotlin and Swift stubs, the `nitro.json` entry, the getter in `src/index.ts`, a fixture page that calls the getter and a Maestro flow stub, and runs nitrogen. Each method of a stub rejects with `Unsupported`. The templates are in `tools/native-module-templates/`. The generator writes no client file: write the typed JS API in `@ferrobase/client` by hand, as `client/src/files.native.ts` (with its web file, its `exports` entry, and a tsconfig that checks the native file against this package, as `e2e-native/fixture/tsconfig.files.json`).

After you change a spec, write `nitrogen/generated` again. The command runs the Nitro version rule first, as above:

```sh
pnpm --dir native run new-module --regenerate [--package <dir>] [--app <dir>]
```

To check that `nitrogen/generated` is the same as a fresh nitrogen run (CI does this):

```sh
pnpm --dir native run new-module --check
```

## The Nitro version rule

An app has one Nitro: the copy that One bundles. The Nitro of this package, of `codegen/` and of the app must be the same version. To check an app, do this command at the root of the repository:

```sh
node native/scripts/check-nitro.mjs --app <app dir>
```

The command fails, and names each file and version, when:

- the versions in `package.json` (peer), `codegen/package.json`, `codegen/pnpm-lock.yaml`, the `package.json` of One and the installed Nitro are not all the same;
- the app tree has more than one copy of `react-native-nitro-modules`;
- `native/node_modules` exists, or a copy of `react-native-nitro-modules` is under `native/` outside `codegen/`.

Do not install packages in `native/`. Install them in `codegen/` only:

```sh
cd native/codegen && pnpm install --frozen-lockfile
```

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

MIT, as the repository (`../LICENSE`).
