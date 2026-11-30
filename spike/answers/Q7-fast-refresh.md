# Q7: Can `rolldown_dev` `DevEngine` drive React Fast Refresh on web and native from Rust?

## Answer
partly — dev mode with full reload works on web with no Node (the v1 minimum), and `DevEngine` driven from Rust produces HMR patches with React Refresh code; the client runtime that applies those patches, and all of native dev mode, were not built.

## Evidence
### Full reload on web (works)
- `spike/scripts/check-dev.sh` → `1 passed`, 3 runs of 3. It starts `spike-build dev` through `scripts/no-node.sh` and runs `fixture/e2e/dev.spec.ts`: the test changes a source file 3 times and waits for the new text on the open page, with no manual reload.
- `spike-build dev` (`crates/spike-build/src/dev.rs`, about 90 lines): `rolldown_dev::DevEngine` with `incremental_build` and `RebuildStrategy::Always` watches the files and rebuilds; the `on_output` callback writes the files; the page polls a build number and reloads.
- File watch and incremental rebuild are inside the `rolldown_dev` crate. No watcher crate was necessary.

### HMR patches from Rust (works on the server side)
- `spike-build hmr-probe` turns on `experimental.dev_mode` and `transform.jsx.refresh`, registers one client with `DevEngine::register_client`, and prints each update from the `on_hmr_updates` callback.
- A change of `lib/build-label.ts` → `hmr: PATCH for probe — 11662 bytes of code, changed ids ["lib/build-label.ts"], has $RefreshReg$: true`.
- A change of `app/styled.tsx` → `hmr: PATCH for probe — 4028 bytes of code, changed ids ["app/styled.tsx"], has $RefreshReg$: true`.
- Both changes gave a patch, not `FullReload`.

### What is missing for Fast Refresh
From the crate's API and docs comments:
- A client runtime in the page (`experimental.dev_mode.implement`): it keeps the module registry, runs a patch, and calls `react-refresh`. Vite supplies its own; vxrn ships one for native (`vxrn` `hmr-runtime`).
- A transport (WebSocket) that sends each patch to its client, and the client's reports back: `register_client` when a page connects, `notify_payload_delivered` when a patch has run, `remove_client` on disconnect.
- The React Refresh runtime and its two globals (`$RefreshReg$`, `$RefreshSig$`) set up before the app code.

## Measurements
| | Value |
|---|---|
| First dev build of the fixture | 81 ms to 84 ms |
| File save to new text on the page, full reload, 9 samples | 184 ms to 296 ms |

The page polls 5 times a second, so up to 200 ms of each sample is poll delay.

## What did not work
- **A race in the first reload script.** The page learned the build number from its first poll, so a build that finished before that poll was never seen, and the test failed. Corrected: the build number is written into the HTML. A real implementation should use a WebSocket.
- **The first `web.rs` refactor ran the build two times** (a duplicated line). Found by a compiler warning.

## Not checked
- **Native dev mode, all of it.** No debug binary was built at any point in the spike (the plan's Task 1 asked for debug binaries and a run of One's own dev server; both were moved to this task and then not done), and `spike-build dev` does not serve a native bundle. A React Native debug binary asks a dev server for its bundle and status, and opens an HMR socket; which endpoints it needs was not recorded.
- **Fast Refresh in a browser** (state kept after a component change). Only the server side is proved.
- Dev mode with the Tailwind and uniwind step (the dev build runs it, but a class added in dev was not tested), and with React Compiler.
- Error overlay, source maps.

## Effect on the design
- Section 8 "Dev mode" stands: full reload is the v1 minimum and it works on web. Fast Refresh is feasible from Rust on the server side.
- Add: Fast Refresh needs a Ferrobase client runtime and a WebSocket transport. vxrn's HMR runtime (MIT) is the reference for native.
- Add: native dev mode is a separate piece of work with its own unknowns (the React Native dev-server protocol). It needs its own spike step before a plan.
- The spec's "the spike gets a question on Fast Refresh" is answered only for web and only for the server side.

## Effort estimate for the real sub-project
Full reload on web: small. Fast Refresh on web: medium. Native dev mode (reload, then Fast Refresh): large, and not yet measured.
