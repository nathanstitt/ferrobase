partly: iPhone answered: over plain HTTP on the LAN the update flow, the refusal and the start time pass on a real iPhone (one assertion failed from a restart artifact, not from the app); dev TLS works on the iPhone once the CA's full-trust switch is on. Android real phone: NOT done (emulator only); the owner runs `scripts/t8-phone.sh android` later.

# Q7: Real phones, dev HTTP and dev TLS

## Question
Does everything that passed on the simulators pass on real phones? What does the development transport (the app talks to an update server on the developer's Mac) need on each platform?

## Real iPhone, plain HTTP (2026-12-05, `evidence/q7-ios-device-http/`)
- Phone: RedBaron, iPhone 17 Pro, iOS 27.2.1. Binary: `Fixture-phone.app` (signed 2026-12-05, fingerprint `8890d8c248c7a62e336b`). Server: `http://10.20.50.120:4443` and `:4444`, no certificate.
- The session ran as two commands. The first (all parts, 16:49:17Z) was ended by the tool that started it, right after `prime`. That is a defect of how it was started, not of the script or the app. Its `install` and `prime` passed (3 of 3). Before it ended, the app also downloaded bundle A (`assets/Q7nlV… 200` at 16:49:52Z in `srv1.log`; `bundles.txt` maps the hash to A).
- The second command (16:50:58Z) ran `updates,refusal,starttime` with no clean install: 27 assertions, 26 ok, 1 failed.
- **The failed assertion is an artifact of the restart:** "1-A: A's bundle downloaded from server 1 over HTTP". A was already on the phone from 16:49:52Z. The app runs A (`start label=A`, `check none`) and correctly did not download it again. With a clean install before step 1 the assertion would see the download. It is not counted as a failure of the product.
- All other steps pass, each from the app's log and the server's log: B newer; roll back to A with no download; C from server 2, older than A; back to A with manifest requests only; same bundle with `check none`; server 1 down: A keeps running, an error line, no crash.
- Refusal: the server answers 426, no asset is asked, the app logs `update-app status=426 error=update-app`, A keeps running, no crash. The person saw the "Update the app" screen (answered `y`).
- Cold start (process start to the bundle's first marker, from the device log), 5 each:

| | starts (ms) | median |
|---|---|---|
| bytecode A | 244, 229, 177, 218, 176 | **218 ms** |
| plain JS J | 528, 510, 523, 562, 518 | **523 ms** |

  So bytecode starts in about 40 % of the plain JS time on this phone. (Simulator: 97 / 481 ms; emulator: 139 / 478 ms.)
- The local network prompt: the person was asked to tap Allow if it showed. Whether it showed after this clean install: not recorded.
- The new log capture (see "Defect found") delivered every step's app lines on the phone.

## Decision (2026-12-05): development uses plain HTTP on the local network
- In development the app talks to the update server on the local network over **plain HTTP**, as Expo does with Metro. A phone needs no CA profile and no trust setting.
- Dev TLS with a private CA stays as an opt-in (`t8-phone.sh <platform> --tls`).
- Production is always public HTTPS.
- **Accepted cost:** the asset hashes in the manifest still protect each asset against a change on the way. Nothing protects the manifest itself on a hostile network in development: a device on the same network can send another manifest (with its own assets and their hashes). This is accepted for development only.

## What dev HTTP needs on each platform

### iOS: no rebuild, no setting on the phone
- The signed phone binary (`reference/bin/Fixture-phone.app`, team `YSNF4RS6C2`, built 2026-12-05) has `NSAppTransportSecurity = {NSAllowsArbitraryLoads: false, NSAllowsLocalNetworking: true}` in its `Info.plist` (One's prebuild writes it). The person does not need Xcode again.
- The server URL is not baked in for this: the app takes it from the deep link `fixture:///?server=<url>` (Task 5), and the script sends `http://<LAN address>:<port>`. The build-time URL `https://charlie-brown.local:4443/hbc-99` is only the default before the first deep link.
- **What `NSAllowsLocalNetworking` permits over HTTP.** From Apple's documentation (NSAllowsLocalNetworking page): it "controls whether App Transport Security (ATS) allows your app to connect to unqualified domains, `.local` domains, and IP addresses"; since iOS 17 ATS "no longer allows connections to IP addresses by default", and this key enables them. The documentation does not name private ranges.
- **Seen:**
  - private IPv4 `10.20.50.120` over HTTP: allowed on the simulator (iOS 26.5, full run below) and on the real iPhone (iOS 27.2.1: the full session above, `evidence/q7-ios-device-http/`; first probe `evidence/q7-http-ios-device-prime/`);
  - a public name (`http://example.com`) and a **public IP** (`http://93.184.215.14`): refused by ATS before any connection, `-1022 The resource could not be loaded because the App Transport Security policy requires the use of a secure connection` (simulator, `evidence/q7-http-ios-sim-ats/`). So in practice "IP addresses" means local addresses, not every IP literal; the exact ranges (172.16/12, 192.168/16, IPv6 link-local) were NOT tested;
  - a `.local` name (`charlie-brown.local`) passes ATS on the simulator (the error was "Could not connect", not -1022). NOT verified on a device; unqualified names NOT tested.
- The script uses the Mac's LAN IP address (verified on device), not the `.local` name.
- The local network prompt is still needed (iOS 14 and later); the binary has `NSLocalNetworkUsageDescription`. On the real iPhone the permission was already given in the TLS runs, so the prompt was not seen again.

### Android: a development APK that permits clear text
- The release config (`scripts/t8-native/network_security_config.xml`, `cleartextTrafficPermitted="false"`) refuses HTTP. Proof on the emulator with `fixture-phone-tls.apk` (`evidence/q7-http-android-emu-release-config-refuses/`): `Network request failed: CLEARTEXT communication to 10.20.50.120 not permitted by network security policy`; the server got no request.
- The development config (`scripts/t8-native/network_security_config-dev.xml`): `<base-config cleartextTrafficPermitted="true">`, trust anchors `system` and `user` (so `--tls` also works with this APK). This is the narrowest honest form: a `<domain-config>` names hosts, it cannot name an IP range, and the Mac's address changes. So clear text is permitted for every destination, and the protection is that **only a development binary carries this file**.
- Input for the design: **debug (development) build type: clear text allowed; release build type: clear text not allowed.** In Gradle this is the resource overlay `src/debug/res/xml/network_security_config.xml` over `src/main/…`. NOT built in the spike: the spike's phone APKs are both of the Release build type (the bundle must be embedded), and `scripts/t8-native-config.sh` selects the file with `TRANSPORT=http|tls` at prebuild time.
- APKs (not in git, `reference/bin/`):

| File | Config | Manifest `usesCleartextTraffic` | Fingerprint | Built by |
|---|---|---|---|---|
| `fixture-phone.apk` | dev (clear text on) | `true` | `7dace758eb92feee7cf6` | `scripts/t8-build-android.sh http` (2026-12-05, 1.5 min incremental) |
| `fixture-phone-tls.apk` | release (clear text off) | `false` | `8890d8c248c7a62e336b` | `scripts/t8-build-android.sh tls` (the APK of 2026-12-01, renamed) |

  Both: Release build type, `arm64-v8a`, signed with the fixture's debug keystore; config seen in the APK with `aapt2 dump` (the release build shortens resource paths: `res/8G.xml`).
- Found: the fingerprint tool has no platform, so the Android-only config file is an input of the iOS fingerprint too. The spike keeps the iOS fingerprint on the release file (`8890d8c…`), so the iOS binary needs no rebuild. **A product fingerprint must be per platform.** And a change of the Android network config is a native change: it changes the Android fingerprint.

## Dry run of the new default (HTTP on the Mac's LAN address `10.20.50.120`, no CA)
- iOS simulator (iPhone 17 Pro Max, iOS 26.5): `TARGET=sim PORT1=5443 PORT2=5444 PORT_CA=5080 scripts/t8-phone.sh ios` → `== ios (sim, HTTP): 0 failed assertion(s)`, 30 assertions (the HTTPS run had 32: the two "no TLS failure" lines are gone). `evidence/q7-http-dryrun-ios-sim/`.
- Android emulator (Medium_Phone, Android 17, arm64): `TARGET=sim PORT1=6443 PORT2=6444 PORT_CA=6080 scripts/t8-phone.sh android` → `== android (sim, HTTP): 0 failed assertion(s)`, 30 assertions. `evidence/q7-http-dryrun-android-emu/`.
- `--tls` still runs: `TARGET=sim scripts/t8-phone.sh android --tls install,prime` installs `fixture-phone-tls.apk` and reports `TLS-FAIL … CERTIFICATE_UNKNOWN`, because the emulator no longer has the dev CA (removed for the negative proof of 2026-12-01). That is the expected result; the CA was not installed again.
- Start time on these virtual devices (not the answer for phones; the Mac's CPU), median of 5:

| | bytecode A | plain JS J |
|---|---|---|
| iOS simulator | 97 ms | 481 ms |
| Android emulator | 139 ms | 478 ms |

## Real iPhone, dev TLS (2026-12-05, before the decision)
- **First run: the CA was not trusted** (`evidence/q7-ios-device-tls-untrusted/`). The app's `fetch`: `-1202 The certificate for this server is invalid`; the device log: `Root certificate is not trusted.`, `HTTP load failed … (error code: -1202 [3:-9813])`; the server: `TLS-FAIL … SSLV3_ALERT_CERTIFICATE_UNKNOWN`. The CA profile was installed, but the full-trust switch (Settings > General > About > Certificate Trust Settings) was off.
- **Second run, with the switch on: TLS works** (`evidence/q7-ios-device-tls/`). The server log after 16:14Z has no `TLS-FAIL` and 50 answers `200` in server 1's log (manifests and asset downloads). So the cause of the first failure is confirmed: the trust switch. Every assertion that reads the server log passed. The 17 failed assertions are all the ones that read the app's log, which was empty (next section). So this run does not prove the app side over TLS. The app side is proved on the phone over HTTP (above); the transport is the only difference.

## Defect found: the iPhone log capture lost every app line (fixed)
- Seen: in the second run `device-syslog.txt` had only `[connected:…]` for the whole run; in the first run the same command wrote 2.8 MB.
- Not the cause: buffering. Stopping the capture did not add lines (38 bytes before, 79 after: only `[disconnected:…]`).
- **Cause (proved on the iPhone):** `idevicesyslog -p Fixture` (libimobiledevice 1.4.0) uses the device's os_trace service. When ONE process of that name runs at the start, it resolves the name to that pid and asks the device for that pid only (`pid_for_proc` in `tools/idevicesyslog.c`). The app of the previous run was still running, so the capture followed a pid that the next launch ended; every later start of the app has a new pid and was not delivered. In the first run no Fixture process ran at the start, so the name was matched on each line and it worked. Probes: app running at the start → 0 lines; app ended first → 6 lines from two pids.
- Second defect, found on the way: the script's `ios_pids` looked for `/Fixture.app/Fixture`, but the installed bundle keeps its file name (`…/Fixture-phone.app/Fixture`), so `stop_app` on the iPhone ended nothing. Every launch uses `--terminate-existing`, so the starts were still cold starts.
- Fix in `t8-phone.sh`:
  - the capture reads the whole log (`idevicesyslog --no-colors -K`) and keeps the app's lines with `grep --line-buffered -F ' Fixture('`. It does not depend on the pid, and it keeps sub-second times (`--syslog-relay -p Fixture` also follows new pids, but its times have no fraction of a second, which the start time needs);
  - `ios_pids` matches an executable that ends with `.app/Fixture`;
  - the `prime` step stops the script with `the app's log is not captured, or the app did not start` when the app's start marker is missing, in place of about 30 failed assertions;
  - Ctrl-C: `trap 'exit 130' INT TERM`, and the EXIT trap ends the capture (a background job of a script ignores SIGINT) and waits until it is gone.
- Proof on the iPhone (HTTP, `prime` only, the installed binary; `evidence/q7-http-ios-device-prime/`): the app ran at the start; the capture got the lines of both launches (pids 8534 and 8535), with `update-app status=426`. The one failed assertion there is `start label=v1`: the app ran the update J of the TLS run, because `install` was skipped on purpose.

## The session script `scripts/t8-phone.sh <ios|android> [--tls] [parts]`
- Default transport HTTP: the servers run without a certificate, no `trust` step, the page on port 8080 has the deep links and a reachability link. `--tls`: the behaviour of 2026-12-01 (CA page, trust step, "no TLS failure" assertions). Output folders: `/tmp/spike2-t8-<platform>-<target>` (HTTP), `…-tls` (TLS).
- `PORT1`, `PORT2`, `PORT_CA` can be set (the dry runs above used other ports while a phone run used the defaults).
- Assertions name the transport: "the server got the app's request over HTTP", "A's bundle downloaded from server 1 over HTTP".
- Parts, the log modes (`syslog`, `file`, `logcat`), the start-time method: as before (`install`, `prime`, `updates`, `refusal`, `starttime`; every step asserted from the app's log AND the server's log).
- Build scripts: `scripts/t8-build-ios.sh device|sim` (no change needed for HTTP), `scripts/t8-build-android.sh http|tls`, both through `scripts/t8-native-config.sh`.

## Dev TLS (opt-in): what was made and proved (2026-12-01)
- `scripts/t8-dev-tls.sh`: a CA (RSA 3072, `CA:TRUE, pathlen:0`, 10 years) and a server certificate (RSA 2048, SHA-256, `serverAuth`, 397 days, SANs: `charlie-brown.local`, `localhost`, `127.0.0.1`, the Mac's LAN addresses), in `spike/dev-tls/` (git-ignored). Apple's TLS server certificate rules are met. A product does this with `rcgen` and `rustls`.
- Mac proof: `evidence/q7-tls-mac.txt`. Simulator without the CA: `evidence/q7-dryrun-ios-sim-noca/`. Emulator negative proofs: `evidence/q7-dryrun-android-emu-negative/`. Full HTTPS dry runs: `evidence/q7-dryrun-ios-sim/`, `evidence/q7-dryrun-android-emu/` (32 assertions each, 0 failed).
- iOS: profile install AND the separate full-trust switch (the real-phone failure above). Android: a CA install in Settings (screen lock PIN needed) AND an APK whose network config trusts user CAs.

## What stays to prove on real phones
- Everything on an Android phone: the HTTP flow with `fixture-phone.apk`, the refusal, the start time. Only the emulator has run it. The owner runs `scripts/t8-phone.sh android` later.
- On the iPhone: step 1-A's download from a clean install in one uninterrupted run (the run of 2026-12-05 restarted after `prime`).
- On the iPhone with dev TLS: the app-log assertions (the TLS run had the capture defect; its server side passed).
- The iOS local network prompt after a clean install (not recorded).
- `.local` names and other private ranges from a phone; client isolation on the person's Wi-Fi.
- The debug/release build type mapping of the Android network config in a real Gradle build (the spike selects the file at prebuild).

## Changes to the design's section 8 (text for the owner to apply)
In "### OTA", replace the line "No manifest signing. Trust is TLS to the server, plus the asset hashes." with:

> - No manifest signing. In production, trust is public HTTPS to the server, plus the asset hashes.
> - **Development transport: plain HTTP on the local network** (as Expo does with Metro). The app gets `http://<LAN address of the dev machine>:<port>` (an IP address, not a name), so the phone needs no certificate and no setting. Accepted cost: on a hostile network a device can send another manifest in development; the asset hashes protect only each asset against its manifest (spike Q7).
> - iOS: App Transport Security permits this with `NSAllowsLocalNetworking = true` (One's prebuild writes it; `NSAllowsArbitraryLoads` stays false). It permits local IP addresses and `.local` names; a public name or a public IP over HTTP is refused (spike Q7). The binary also needs `NSLocalNetworkUsageDescription`, and the user allows local network access once.
> - Android: the debug build type carries a network security config with `cleartextTrafficPermitted="true"` (Android cannot limit clear text to an address range); the release build type has clear text off. So the development binary is not the store binary on Android, and the network config is an input of the Android fingerprint only. **The fingerprint is per platform.**
> - Dev TLS with a private CA is an opt-in for testing HTTPS: it needs a CA profile plus the full-trust switch on iOS, and a user-CA install plus a binary that trusts user CAs on Android.
