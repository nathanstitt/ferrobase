partly: prepared, the phone run is not done

# Q7: Real phones and dev TLS

## Question
Does everything that passed on the simulators pass on real phones? What does dev TLS (a certificate that the phones trust) need on each platform?

## State on 2026-12-01
- Prepared: the dev CA and the HTTPS update server, the Android phone binary, the iPhone binary up to signing, the session script, the person's checklist (`Q7-phone-checklist.md`).
- Proved without a phone: the HTTPS server from the Mac with `curl --cacert`; the full session script on the iOS simulator and on the Android emulator, with HTTPS on the Mac's LAN address and the dev CA installed in the simulator and the emulator; and what fails when the trust is missing.
- NOT done: a run on a real phone. The iPhone binary is NOT signed: Xcode's Apple account session is no longer valid (see "Binaries").

## Dev TLS

### What was made
- `scripts/t8-dev-tls.sh` (openssl): a CA (RSA 3072, `basicConstraints critical CA:TRUE, pathlen:0`, `keyUsage keyCertSign, cRLSign`, 10 years) and a server certificate (RSA 2048, SHA-256, `extendedKeyUsage serverAuth`, 397 days, subjectAltName `charlie-brown.local`, `localhost`, `127.0.0.1` and each LAN address of the Mac). Apple's rules for a TLS server certificate (iOS 13 and later: SAN, serverAuth, at most 825 days, RSA 2048 or more, SHA-256) are met.
- The files are in `spike/dev-tls/` (git-ignored; the CA key is not committed). The CA is kept across runs, so a phone trusts it once. The server certificate is made again when the Mac's address changes (`t8-phone.sh` does this itself).
- Nothing was added to this Mac's trust store. `mkcert` is installed but was not used: its normal use (`mkcert -install`) changes the system trust store.
- A real `ferrobase` would do this in Rust: `rcgen` makes the CA and the certificate, `rustls` serves them. The iOS profile is the CA in DER form (or a small plist `.mobileconfig`); both need no extra tool.
- `scripts/update-server.py` now takes `--host <LAN address>` and `--tls-cert`/`--tls-key`. A failed handshake goes into its request log as `TLS-FAIL <peer> <reason>`. `t8-phone.sh` also serves the CA file and a page with the deep links over plain HTTP on port 8080, for the phone's browser.

### Proof from the Mac (`evidence/q7-tls-mac.txt`)
- `openssl verify -CAfile dev-tls/ca.pem dev-tls/server.pem` → `OK`.
- `curl --cacert dev-tls/ca.pem https://10.10.50.158:4443/…/manifest.json` → 200, TLS 1.3, `subjectAltName: host "10.10.50.158" matched cert's IP address`.
- `curl` with no `--cacert` → `SSL certificate problem: unable to get local issuer certificate`; the server log has `TLS-FAIL … TLSV1_ALERT_UNKNOWN_CA`.

### iOS: what the phone and the app need
- The phone: install the CA as a profile (Safari from `http://<Mac>:8080/`, or AirDrop), Settings > General > VPN & Device Management > Install, then Settings > General > About > Certificate Trust Settings > full trust ON. The second switch is separate; without it the CA is installed but not trusted for TLS.
- App Transport Security: nothing more. One's prebuild already writes `NSAllowsLocalNetworking = true` (and `NSAllowsArbitraryLoads = false`) into the fixture's `Info.plist`. ATS does not replace the trust check: a certificate from an untrusted CA fails in all cases (simulator run below).
- Local network: iOS 14 and later asks the person once before the app connects to a LAN address. The binary now has `NSLocalNetworkUsageDescription` (set in `vite.config.ts` as `ios.infoPlist`, which One's prebuild supports; written into the generated `Info.plist` by `scripts/t8-native-config.sh`). The simulator has no such prompt; this is NOT checked yet.
- Simulator proof (`evidence/q7-dryrun-ios-sim-noca/`): with the CA removed from the simulator's trust store, the app's first `fetch` fails with `Network request failed: The certificate for this server is invalid. You might be connecting to a server that is pretending to be "10.10.50.159"…`; the server log has `TLS-FAIL`; the script exits non-zero. With `xcrun simctl keychain <udid> add-root-cert dev-tls/ca.pem`, all steps pass (below).
- Found: `xcrun simctl keychain <udid> reset` does NOT remove a root added with `add-root-cert` (it stays in the simulator's `TrustStore.sqlite3`). The negative run removed it from that file with the simulator shut down.

### Android: what the phone and the app need
- The phone: a screen lock PIN; then Settings > Security & privacy > More security & privacy > Encryption & credentials > Install a certificate > CA certificate > INSTALL ANYWAY > PIN > the file (Android 17 emulator; the menu path was seen, not assumed). Since Android 11 an app cannot install a CA itself; only Settings can.
- The app: since Android 7 an app trusts only the system CAs. The release APK has `res/xml/network_security_config.xml` with `<base-config cleartextTrafficPermitted="false">` and trust anchors `system` and `user`, and `android:networkSecurityConfig` in the manifest (`scripts/t8-native/network_security_config.xml`; seen in the APK with `aapt2 dump`). `<debug-overrides>` would not work here: it applies only to a debuggable build, and the phone APK is a release build.
- Emulator proof (`evidence/q7-dryrun-android-emu-negative/`):
  - The Q4 APK (no network security config) with the dev CA installed as a user CA: `CertPathValidatorException: Trust anchor for certification path not found`, server `TLS-FAIL … CERTIFICATE_UNKNOWN`.
  - The phone APK with the dev CA removed: the same error.
  - The phone APK with the dev CA installed: all steps pass (below).
- Consequence for the product: dev TLS on Android needs a build variant for development that trusts user CAs (or that contains the project's dev CA as `@raw/…` in its trust anchors, which needs no step on the phone; NOT tried). A store build must not trust user CAs; production uses a certificate from a public CA. So the dev-TLS trust is a property of the development binary, and it is a native change: it changes the fingerprint.

## Binaries (not in git; `spike/reference/bin/`)

| File | What | State |
|---|---|---|
| `fixture-phone.apk` | Release, `arm64-v8a` only, 70 MB, signed with the fixture's debug keystore (`CN=Android Debug`), network security config above, clear text off | built, `adb install` and all steps pass on the emulator (arm64) |
| `Fixture-phone-unsigned.app` | Release, `iphoneos` arm64 (`generic/platform=iOS`), 65 MB, `CODE_SIGNING_ALLOWED=NO` | built; cannot be installed |
| `Fixture-phone.app` | the same, signed for team `YSNF4RS6C2` | NOT built: `scripts/t8-build-ios.sh device` stops with `Unable to log in with account '…'. The login details … were rejected.` and `No profiles for 'org.ferrobase.spike.fixture' were found`. Xcode's account session must be renewed first (checklist step 1). The derived data for the device build (`fixture/ios/build/dd`, 5.9 GB) is kept so that the signed build is incremental. |
| `Fixture-phone-sim.app` | the same project, Release for the simulator | the dry run |

All carry:
- both launcher patches (`one-2.24.0-updates-runtime-url.patch`, `…-server-wins.patch`; `patch -R --dry-run` passes on `node_modules/one`; the fingerprint line `native one 2.24.0 18d28de1…` equals Q5's patched One);
- `runtimeVersion` = fingerprint **`8890d8c248c7a62e336b`** (Q5's was `5e9a21c0075632d98638`). It changed because the native config changed: `vite.config.ts` (update URL, `NSLocalNetworkUsageDescription`) and the new Android file. `spike/crates/fingerprint` has a new option `--native-file <file>` for a native file that One's config cannot express; the network security config is passed with it. Seen in `one-updates-embedded.json` of each binary and in `Info.plist` / the APK manifest;
- the build-time update URL `https://charlie-brown.local:4443/hbc-99` (the HTTPS server on the Mac's `.local` name);
- the JS bundle that One's own build embeds (bytecode 99, `c6 1f bc 03 … 63`), label `v1`.

How the phone gets the server's URL: the deep link `fixture:///?server=https://<LAN address>:4443` that the app already reads (Task 5). The script sends it (`xcrun devicectl device process launch --payload-url`, `adb shell am start -d`). The CA page also has the two deep links as a fallback for a tap in the phone's browser. The address is used, not the `.local` name, because Android's `.local` resolution is not certain; the certificate names both.

## The session script `scripts/t8-phone.sh <ios|android> [parts]`
- Parts: `preflight` (tools, the binary's runtimeVersion = the fingerprint, the certificate names the current address, ports free, exactly one connected and unlocked device), `trust`, `install`, `prime` (first start; iOS: the local-network tap; the app's `fetch` must reach the HTTPS server: 426 from an empty server), `updates` (Task 5 steps 1 to 7), `refusal` (Task 6: 426, "Update the app", A keeps running; iOS phone: the person answers y/n, elsewhere Maestro), `starttime`.
- Every step is asserted from the app's log AND the server's request log, as `t5-server-wins.sh`. A missing log is a failure, not a pass. Exit non-zero on a failed assertion.
- App log: Android `adb logcat` (phone and emulator alike). iOS phone: `idevicesyslog` (libimobiledevice 1.4.0, installed) over USB, the whole session. Fallback `LOGMODE=file`: each marker line also goes to the app's `Documents/spike-log.txt` (a change in `fixture/lib/spike-updates.ts`), read with `xcrun devicectl device copy from --domain-type appDataContainer`; "no crash" then compares the app's crash reports before and after (`devicectl device info files --domain-type systemCrashLogs`). The file mode passed on the simulator (`evidence/q7-dryrun-ios-sim-filelog/`).
- Start time: from the start of the app's process to the bundle's first marker (`[spike-upd] start label=`), both from the device's own log, 5 cold starts, median. Process start: Android `ActivityManager: Start proc <pid>:<package>`; iOS the first log line of the marker's pid. Two bundles, both as updates (no re-signing needed): A = `spike-build` bytecode 99, J = the same build as plain JS (`HBC=js scripts/publish-update.sh`). Not possible in `LOGMODE=file`.

## Dry run (simulator and emulator, HTTPS on `10.10.50.159`, the dev CA installed)
- iOS simulator (iPhone 17 Pro Max, iOS 26.5): `TARGET=sim scripts/t8-phone.sh ios` → `0 failed assertion(s)`, 32 assertions, about 6 minutes (`evidence/q7-dryrun-ios-sim/`).
- Android emulator (Medium_Phone, Android 17, arm64): `TARGET=sim scripts/t8-phone.sh android` → `0 failed assertion(s)`, 32 assertions, about 6 minutes (`evidence/q7-dryrun-android-emu/`). The CA was installed through the Settings screens (driven with `adb` and `uiautomator`), as the person will do it.
- Start time on these virtual devices (not the answer for phones; the Mac's CPU):

| | bytecode A, median of 5 | plain JS J, median of 5 |
|---|---|---|
| iOS simulator | 88 ms (82 to 98) | 425 ms (386 to 454) |
| Android emulator | 200 ms (192 to 214) | 572 ms (539 to 644) |

## What could not be prepared without a phone
- The signed iPhone binary (the Apple account session; the device's registration is in the team: the profile `com.argosity.lovestatue` lists its UDID).
- The parts of the script that only a phone runs: `devicectl` launch with `--payload-url`, `devicectl device info processes` and `lockState` (their JSON field names are from the help text, not seen), `idevicesyslog` on iOS 27.2.1, its time format (the parser needs sub-second times; it says `NA` and the check fails if they are missing), `devicectl device copy from`. Where a call can fail silently, a later step still catches it: each launch uses `--terminate-existing`, so a failed stop still gives a cold start.
- The iOS local-network prompt, the CA profile and full-trust screens on iOS 27, and the CA screens of the person's Android phone.
- Wi-Fi: whether the network lets the phones reach the Mac (client isolation). The checklist has a test and a way around.

## Not checked
- Everything on a real phone (the question itself).
- The `.local` name from a phone (the script uses the address).
- A dev CA embedded in the Android APK (`@raw` trust anchor).

## Consequence for 5b and 5c (so far)
- 5c's dev server needs a dev CA: make it once per developer (rcgen), serve with rustls, and serve the CA file for the phone. iOS needs two manual trust steps on the phone; Android needs a CA install in Settings with a screen lock AND a development build that trusts it.
- The development binary is not the store binary on Android (network security config), and a dev-TLS change is a native change (new fingerprint).
