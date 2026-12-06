# Native spike 2: summary

Date: 2026-12-05. Branch `native-spike-2`. Fixture: the One 2.24.0 app of the first spike (React Native 0.88, Hermes, bytecode 99).

**Scope.** One Mac (macOS, arm64). Q0 to Q6 ran on the iOS simulator and the Android emulator only. In this file the mark **[sim]** means "proved on the simulator and the emulator only". Q7 ran on one real iPhone. No real Android phone was used. Nothing ran on Linux.

## Answers

| # | Question | Answer |
|---|---|---|
| Q0 | Does the first spike's baseline still hold? | **Yes [sim].** Clean rebuilds pass the first spike's Q2, Q3 and Q8 checks on both platforms. |
| Q1 | Is view-config codegen necessary, and can Rust do it? | **Yes [sim].** Without it, codegen components fail. The crate `swc_react_native_codegen` 0.4.1 equals Babel for 121 of 121 specs; both apps render every tested component. |
| Q2 | Which of One's `node_modules` patches does Ferrobase need? | **Partly [sim].** 3 of 13: react-native-maps and gesture-handler (native), react-native-web (web). One patch proved in memory on both devices. Maps and gesture-handler not run on a device. |
| Q3 | Was the first spike's failed update run a defect? | **Partly [sim].** 20 of 20 runs pass on each platform. 10 fault cases on each: no crash, no partial bundle, the old bundle stays. The cause of the old failure is not proved. |
| Q4 | Can the server's bundle win (also an older one)? | **Yes [sim].** A patch of the two One launchers (about 35 lines each). 3 of 3 scripted runs on each platform. Same bundle id on Linux NOT checked. |
| Q5 | Fingerprint, and "update the app" for a binary with no bundle? | **Yes [sim].** Rust computes the fingerprint; it is the binary's `runtimeVersion`. The server answers 426 for an unknown (bytecode, fingerprint); the app shows "Update the app" and keeps its bundle. |
| Q6 | uniwind on native? | **Yes [sim].** The native style module is byte-equal to uniwind's Metro output; 73 checks on each platform. The human accepted the screenshots. Dev mode not checked. |
| Q7 | Real phones; what does the dev transport need? | **iPhone: yes. Android phone: NOT done (emulator only).** Over plain HTTP on the LAN the full update flow, the refusal and the start time pass on a real iPhone (one assertion failed from a restart artifact, not from the app). Bytecode cold start 218 ms, plain JS 523 ms (medians of 5). Dev TLS works on the iPhone after the CA's full-trust switch is on. |

## Decisions

### Made
- **2026-12-05: development transport.** In development the app talks to the update server on the LAN over plain HTTP (as Expo does with Metro). Dev TLS with a private CA is an opt-in. Production is always public HTTPS. Accepted cost: in development nothing protects the manifest on a hostile network; the asset hashes protect only each asset against its manifest.
- The decisions of the first spike stay (one Hermes compiler for each Ferrobase version, no plain JS fallback in production, Maestro, uniwind, the Rust `tailwind` crate).

- **2026-12-05: fingerprint.** One fingerprint for each platform. Before, one fingerprint covered both platforms, so an Android-only file (the network config) changed the iOS fingerprint (Q5, Q7).
- **2026-12-05: where the development binary comes from.** Each app builds its own binary. Ferrobase does not ship a "dev client" binary.
- **2026-12-05: launcher patches.** Ferrobase ships patches of One's launchers (run-time URL, server bundle wins, the `stage()` hash fix). A later decision can replace the patches with a fork or an own build. Each patch change is a native change: new fingerprint, new store binaries (Q4, Q5).
- **2026-12-05: the refusal path.** Ferrobase patches One's native `check()` so that it returns the status and the body. Then the JS pre-request at each start is not necessary. The spike did not build this patch; it built the JS pre-request only. The patch must be in the first store binary (Q5).
- **2026-12-05: view-config codegen crate.** Use `swc_react_native_codegen` (one maintainer) with a Babel snapshot test. The fallback is a port of about 600 to 900 lines (Q1).
- **2026-12-05: gesture-handler** goes into the native e2e fixture, so that its patch is proved on a device (Q2).
- **2026-12-05: the bundle id of the embedded bundle.** The build writes the calculated bundle id into the embedded manifest, so that a server can name the store bundle. Before, the id was a random UUID (Q4).

### Open
1. **Android network config by build type.** Waits for the run on a real Android phone. Proposal: the debug build type allows clear text (Android cannot limit it to an address range); the release build type has clear text off. So the Android development binary is not the store binary (Q7). The spike did not build this as a Gradle build-type overlay **[emulator only]**.

## Changes to the design's section 8 (text for the owner to apply)

In "### OTA":
- Replace "No manifest signing. Trust is TLS to the server, plus the asset hashes." with:
  > - No manifest signing. In production, trust is public HTTPS to the server, plus the asset hashes.
  > - **Development transport: plain HTTP on the local network.** The app gets `http://<LAN address of the dev machine>:<port>` (an IP address), so the phone needs no certificate and no setting. Accepted cost: on a hostile network a device can send another manifest in development (spike Q7).
  > - iOS: ATS permits this with `NSAllowsLocalNetworking = true` (`NSAllowsArbitraryLoads` stays false). It permits local IP addresses and `.local` names. A public name or a public IP over HTTP is refused [the refusals: simulator only]. The binary needs `NSLocalNetworkUsageDescription`, and the user allows local network access once.
  > - Android: the debug build type has a network security config with `cleartextTrafficPermitted="true"`. The release build type has clear text off [emulator only].
  > - Dev TLS with a private CA is an opt-in: a CA profile plus the full-trust switch on iOS; a user-CA install plus a binary that trusts user CAs on Android.
- In "**Runtime version:**", add: "The fingerprint is computed for each platform. It covers the native modules and their native files, the app's native config (also files that One's config cannot express, such as Android's network security config) and the bytecode version."
- In "**Bundle id:**", replace "the comparison is not built yet" with "the patched launcher compares it (spike Q4). The id must not depend on the build directory or the machine. The same id on Linux is not proved."
- In "**Update selection:**", replace "it is not built yet" with "the spike built it as a patch of One's two launchers, about 35 lines each [simulator and emulator]; it also passed on a real iPhone (Q7)."
- Add: "**Refusal:** a server with no bundle for (bytecode version, fingerprint) answers 426. A patch of One's native `check()` gives the status and the body to JS, and the app shows 'Update the app'. It downloads nothing and keeps its bundle. (The spike read the status with a JS request before One's check; the `check()` patch is not built.)"
- Add: "A failed check looks like 'no server' to JS. The client logs the error code and tries again at the next start. iOS stops a request after 30 s, Android after 120 s, so the manifest answer must be fast (static, cached)." (Q3)
- Add: "An update bundle is built by Ferrobase, not by One. It gets the same transforms as the bundle in the binary (view-config codegen, the in-memory patches). The native e2e flows run on an update bundle before it is published." (Q1, Q2)

In "### Steps" (the build): add view-config codegen (before the Flow strip), and the three in-memory transforms with their anchor checks and the drift check against One's patch list (Q1, Q2).

## Risks
- **Linux is not proved.** It is the server's main target. The same bundle id and the Hermes compiler on Linux are open (Q4).
- **One upgrades.** The launcher patches, the in-memory transforms and the codegen crate follow One and React Native. The drift check finds a changed patch list. The launcher patches need a review for each One release.
- **Crates with one maintainer:** `swc_react_native_codegen` (Q1) and the `tailwind` crate (first spike).
- **uniwind internals.** The adapter depends on uniwind's source layout and on the npm Lightning CSS AST form (Q6). Dev mode is not checked.
- **The first spike's failed update run** has no proved cause (Q3).
- **Real phones.** Only one iPhone ran. No real Android phone ran. The local network prompt after a clean install was not recorded.
- **The dev transport on a hostile network** (accepted for development, above).
- **App Store review** of an app that downloads code and changes its update server (accepted in the design).

## Not proved
- Everything on a real Android phone. The owner runs `scripts/t8-phone.sh android` later (`Q7-phone-checklist.md`).
- On the iPhone: step 1-A's download in one run from a clean install (the run restarted after `prime`), and the app-log side over dev TLS.
- Q0 to Q6 on any real phone. react-native-maps and gesture-handler on a device (Q2).
- Linux (all questions).
- The Android debug/release overlay in a real Gradle build (Q7).
- uniwind dev mode (Q6).

## Estimate of parts 5b and 5c, in tasks
Rough. One task is one plan task of about half a day to two days.

**5b: native bundles, about 16 tasks.**
1. The view-config codegen transform with One's file test, and a Babel snapshot test (Q1).
2. The three in-memory transforms with anchor checks (Q2).
3. The patch drift check in CI (Q2).
4. to 10. uniwind native, 7 tasks: share 5a's sandbox; the npm-form CSS AST with a corpus test; the native style module; the resolver rules; a reference test for each release; the device test; dev mode (Q6).
11. The per-platform fingerprint in Rust, with the native config files (Q5, Q7).
12. The native e2e runner: Maestro, assertions from the app log and the server log, a fixture with codegen components and gesture-handler (Q1, Q2, Q3).
13. The release build commands and build rules (clean `android/.gradle`; on iOS delete only `build/dd`) (Q0, Q3, Q4).
14. The Android network config by build type (Q7).
15. A Linux build of the pipeline and of the Hermes compiler.
16. The same bundle id on macOS and Linux (Q4).

**5c: OTA updates, about 14 tasks.**
1. Manifest and asset serving by (platform, bytecode version, fingerprint), with 426 for an unknown pair (Q5).
2. Build a bundle on the first request and cache it; the bundle id from the build inputs (Q4).
3. Carry the launcher patches (run-time URL, server wins, `stage()` fix), and send the fixes upstream (Q4).
4. The bundle id in the embedded manifest (Q4).
5. The `check()` patch (status and body to JS) and the "Update the app" screen (Q5).
6. Client: error codes, logging, and a new try at the next start (Q3).
7. Channels in the URL path.
8. Keep the last N updates for rollback.
9. Admin API: report that a new store binary is necessary.
10. The dev server on the LAN over HTTP; the app gets the URL (typed, a deep link or a QR code) (Q7).
11. Opt-in dev TLS: an `rcgen` CA and certificate, `rustls`, the CA download page (Q7).
12. The update e2e flow on the simulator and the emulator (the `t5`/`t8` scripts as test-runner steps).
13. A publish gate: run the native e2e flows on an update bundle before it is published (Q1).
14. Real-phone checks from a checklist: one iPhone and one Android phone.
