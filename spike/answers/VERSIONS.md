# Versions used in the spike

## App side (the fixture)
| Item | Version |
|---|---|
| One / vxrn | 2.24.0 |
| React | 19.3.0 |
| React Native | 0.88.0 (New Architecture, Hermes V1) |
| hermes-compiler (npm) | 260318099.0.4, bytecode version 99 |
| react-native-reanimated / worklets | 4.7.2 / 0.13.1 |
| react-native-web | 0.21.4 |
| Tailwind CSS / uniwind | 4.3.5 / 1.14.0 |
| Vite | 8.4.0 |
| Rolldown (npm, used by One) | 1.3.3, pinned by a pnpm override. 1.3.4 breaks native apps at start (see Q2) |
| oxc-transform / oxc-transform-react (npm) | 0.148.0 / 0.145.0 |

## Build tool (`spike-build`)
| Item | Version |
|---|---|
| Rust | 1.100.1, pinned in `spike/rust-toolchain.toml` (the machine's default 1.91.1 is too old for Rolldown) |
| rolldown / rolldown_dev / rolldown_common (crates) | =1.3.2 |
| Oxc, inside Rolldown | 0.158 |
| oxc_react_compiler, oxc_parser, oxc_semantic, oxc_codegen | 0.143.0 |
| SWC: swc_common / swc_ecma_ast / swc_ecma_parser | 26 / 29 / 45.1.6 (the versions that the worklets crate needs) |
| swc_react_native_worklets | 0.4.1 |
| rquickjs | 0.15.0 |
| lightningcss | 1.0.0-alpha.72 |
| tailwind (third-party Rust port) | 0.6.0 |
| Hermes source tags | hermes-v260318099.0.4 (bytecode 99), hermes-v250829098.0.19 (bytecode 98) |

Exact versions of every crate are in `spike/Cargo.lock`.

## Tools
| Item | Version |
|---|---|
| Xcode | 27.2 (27B52) |
| Android build-tools / NDK | 37.0.0 / 27.1.12297006 |
| JDK for Gradle | Zulu 17.0.17 |
| Node / pnpm (fixture and test tools only) | 25.2.0 / 12.9.1 |
| Maestro | 2.6.1 |
| Playwright | 1.65.1 |

## Reference bundle sizes (One's own build, minified)
The fixture grew during the spike; these are the sizes at the end. The sizes in Q2 are from the time of that task. The reference bundles and binaries are not in git; `scripts/check-reference-web.sh` and the native build commands in the plan make them again under `spike/reference/`.

| File | Bytes |
|---|---|
| iOS Hermes bytecode (`reference/ios/main.jsbundle`) | 2779659 |
| Android Hermes bytecode (`reference/android/index.android.bundle`) | 3371296 |
