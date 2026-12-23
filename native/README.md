# @ferrobase/native

The native modules of Ferrobase for Android and iOS. Each module is a Nitro hybrid object (Nitro 0.37.1, the version that One 2.24.0 bundles). An app adds this package next to `@ferrobase/client`. The JS API is in `@ferrobase/client`.

The package has no modules yet.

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

## Licence

MIT, as the repository (`../LICENSE`).
