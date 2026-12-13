# Part 5e: checklist for real phones and the host trust

Needs these tasks merged first: Task 28 (`--lan` and `--device`), Task 29 (the two listeners and the guard) and Task 35 (the native sign-in, done: part 1c is merged). `ferrobase dev --lan` starts with real sign-in; make the test user with `ferrobase auth create-user` before each start (see the start line of part 3).

The owner does this list. No automated test does it: a test cannot hold a real phone, the local network prompt of iOS, or the dialog of macOS that asks for your password. Write the date, the phone model and the OS version at the end of each part. A line that fails is a defect: write what you saw.

Use the fixture of the repository (`e2e-native/fixture`) with its debug binaries, or your own One app with the debug network config of the README ("The network config of your debug binary"). The commands use the port 8081, which a stock debug binary asks for.

## 1. What you need

- [ ] An iPhone and an Android phone, on the same Wi-Fi as the Mac. The phone and the Mac can reach each other (no isolation of the clients on the access point).
- [ ] The Mac's LAN address: `ipconfig getifaddr en0`. It must be a private address (10/8, 172.16/12 or 192.168/16). Write it here: `______`.
- [ ] The address of each phone: Settings > Wi-Fi > the network > the IP address (iPhone); Settings > About phone > Status > IP address (Android). A phone with a private Wi-Fi address (a rotating address) gives another address at each connection: turn that off for this network. Write the addresses here: `______`, `______`.
- [ ] A debug binary of the fixture on each phone, built with the current sources: `e2e-native/build-binaries.sh ios debug` and `e2e-native/build-binaries.sh android debug` (the phone needs a signed build for iOS: use your own team in Xcode).
- [ ] A second machine (a laptop on the same Wi-Fi, with `curl`). Write its address: `______`.

## 2. The LAN listener and the guard

- [ ] Start: `ferrobase dev --app e2e-native/fixture --data /tmp/5e-data --native ios --native android --port 8081 --lan <the Mac's address> --device <iPhone address> --device <Android address>` (first make the test user with `ferrobase auth create-user --data /tmp/5e-data --app e2e-native/fixture --public-url http://127.0.0.1:8081 --id 0616C696365000000000000000 --email alice@example.test --role member --name Alice --password-stdin`; `dev` has no unverified-user mode since part 1c, and the lab of the fixture signs in as that user). The `ready` line has `addresses` with the target `lan` (`http://<the Mac's address>:8081`). The log has no warning about the `--device` addresses.
- [ ] From the second machine (its address is not in `--device`): `curl -i http://<the Mac's address>:8081/status` gives `403`. The same for `curl -i "http://<the Mac's address>:8081/index.bundle?platform=ios"`. The server log has no `bundle` event for it.
- [ ] From the Mac: `curl http://127.0.0.1:8081/status` gives `packager-status:running`.

## 3. The iPhone on the LAN

- [ ] Open the debug app. Shake the phone (or use the dev menu), choose "Configure Bundle Location", and write `<the Mac's address>:8081`. Reload.
- [ ] iOS shows the prompt "would like to find and connect to devices on your local network" (the text is the `NSLocalNetworkUsageDescription` of the debug binary). Allow it. If you refuse it, the app cannot load the bundle: that is the expected result of a refusal, and the prompt does not come again (Settings > Privacy > Local Network).
- [ ] The app starts and shows the screen of the fixture. The `ready` line or the log has a `native` event with `state: connected` and `platform: ios`. The event has `fingerprint`, and no `warning`.
- [ ] Change a text in the fixture's `app/index.tsx`. The new text shows on the phone in about a second, with no reload (the counter keeps its value).
- [ ] Make a syntax error in the file. The red screen shows with the file and the line. Fix it: the red screen goes and the counter keeps its value.
- [ ] A deep link with a fragment (B15, part 1: the incoming link). Part 1c did NOT check this; this line is the check, made by hand, on the iOS simulator and on the Android emulator. With the fixture app running, send `<the app's scheme>://<a route>#code=x`: on iOS `xcrun simctl openurl booted '<link>'`; on Android `adb shell am start -W -a android.intent.action.VIEW -d '<link>' org.ferrobase.e2e.fixture`. Expected: the app opens the route; `Linking.getInitialURL()` (cold start) or the `url` event of `Linking` (running app) holds the whole link with `#code=x`; the dev socket stays connected (no `native` event with `state: gone`). Write what you saw on each platform.
- [ ] `Linking.openURL` opens the system browser (B15, part 2: the outgoing link), on both platforms. In the fixture app, call `Linking.openURL('https://example.com/#x')` (a temporary button, or the console of the dev lab). Expected: Safari (iOS simulator) or the system browser (Android emulator) opens `https://example.com/#x` with the fragment; the app goes to the background and returns when you switch back, with its dev socket still connected. A link that returns to the app (`<scheme>://<route>#code=x` typed in that browser) reaches the app whole, as in the line above.
- [ ] A phone that uses another address: take the phone off the `--device` list (start again with no `--device` for it). The app cannot load its bundle (the phone gets 403), and no `bundle` event is written.

## 4. The Android phone

- [ ] By USB, with developer options on and USB debugging allowed: `ferrobase dev device --port 8081` runs `adb reverse tcp:8081 tcp:8081` for the phone (the output has one line for it). Open the debug app: it loads the bundle through the reverse (`localhost:8081`).
- [ ] Then by the LAN: unplug the cable, open the dev menu, choose "Change bundle location", and write `<the Mac's address>:8081`. Reload. The app loads its bundle over the LAN (the phone is in `--device`). The debug binary of the fixture permits clear text to the Mac's address (the debug network config).
- [ ] The `native` event has `platform: android`, a `fingerprint` and no `warning`.
- [ ] Change a text: it shows with no reload. A syntax error shows the red screen; the fix removes it.

## 5. The fingerprint warning

- [ ] Change the native set of the app (for example add a line to `ferrobase.nativeFiles` in the `package.json` of the fixture) while the debug binary is on the phone, and let the phone connect again. The `native` event has a `warning` that says `the debug binary was built for another native set`, the log has the same line, and the phone shows one `console.warn` (a yellow LogBox entry). The app keeps running: build the debug binary again, and the warning is gone. Put the `package.json` back.
- [ ] Add a path that does not exist to `ferrobase.nativeFiles` (for example `"ios-extra/Missing.plist"`). The fingerprint cannot be computed, so the server writes a warning in its log ("no debug fingerprint computed"), keeps the last good value, and the phone gets no new warning. A path that is wrong is therefore not shown on the phone: read the server log.

## 6. The trust of the Mac (`ferrobase dev trust`)

No automated test runs this part: it changes the trust settings of your user.

- [ ] Start `ferrobase dev --app e2e-native/fixture --data /tmp/5e-data --native ios --port 8081 --tls` and note `tlsUrl`, `caUrl` and `caFingerprint` of the `ready` line.
- [ ] Without the trust: `curl https://localhost:8443/status` fails with a certificate error (exit 60). Safari on the Mac shows a warning for `https://localhost:8443/status`.
- [ ] Run `ferrobase dev trust` (with no `--udid`, `--serial` or `--all-booted`). The dialog of macOS asks for your password. The output has one line for the host, `ok`, and the fingerprint of the CA. No simulator and no emulator is changed: `xcrun simctl keychain <udid> ...` is not run (look at the output: it has only the host line).
- [ ] The host trusts the CA for TLS only (`-p ssl`): `curl https://localhost:8443/status` with no `--cacert` gives `200`. Safari on the Mac opens `https://localhost:8443/status` with no warning.
- [ ] Open Keychain Access: the certificate "ferrobase development CA" (this case) is in the login keychain, and its trust settings say "Secure Sockets Layer (SSL): Always Trust" and no other policy.
- [ ] Run `ferrobase dev trust --remove`. The output has one line for the host. `curl https://localhost:8443/status` fails again with exit 60. The CA directory (`~/Library/Application Support/ferrobase/dev-ca`) does not exist.
- [ ] A named device: with a booted simulator `<udid>`, `ferrobase dev trust --udid <udid>` installs the CA there and in no other simulator. With a second simulator booted, `--all-booted` is the way to include it: read the output before you use that flag, because it changes each booted simulator and each running emulator. Then `ferrobase dev trust --remove --udid <udid>` and `xcrun simctl keychain <udid> reset` as the output says.

## 7. The CA on each phone

- [ ] On the Mac: `ferrobase dev trust` made the CA (part 6, or `dev --tls`). The `ready` line gives `caUrl` and `caFingerprint` (the SHA-256, in pairs with colons). Write the first 8 pairs here: `______`.
- [ ] iPhone: open `http://<the Mac's address>:8081/__ferrobase/dev/ca.pem` in Safari and allow the download. Settings > General > VPN & Device Management > the profile > Install. **Before you turn on trust, open the profile > More Details and compare its SHA-256 fingerprint with `caFingerprint`.** They must be the same. If not, stop: another device on the network gave the phone a CA of its own (TLS review of Task 32, item 1).
- [ ] iPhone: turn on full trust in Settings > General > About > Certificate Trust Settings. Safari opens `https://<the Mac's address>:8443/status` with no warning.
- [ ] Android phone: download the same URL. Settings > Security > Encryption & credentials > Install a certificate > CA certificate. **Compare the SHA-256 fingerprint that Settings shows for the certificate with `caFingerprint` before you install it.** Chrome opens `https://<the Mac's address>:8443/status` with no warning.
- [ ] After the first trust, the phone gets `ca.pem` again from `https://<the Mac's address>:8443/__ferrobase/dev/ca.pem` and the fingerprint is the same.
- [ ] Remove the CA from each phone when the part is done (iPhone: the profile; Android: Settings > Encryption & credentials > User credentials), and run `ferrobase dev trust --remove`.

## 8. Sign-in

- [ ] Start for this part: `ferrobase dev --app e2e-native/fixture --data /tmp/5e-data --native ios --native android --port 8081 --lan <the Mac's address> --device <phone address> --tls --tls-port 8443 --public-url https://<the Mac's address>:8443`, after `ferrobase auth create-user` for the test user as in part 3.

- [ ] A browser on the phone signs in over TLS: `https://<the Mac's address>:8443` (a page on the LAN over HTTP is refused with `insecure_transport`). The `--public-url` is `https://<the Mac's address>:8443`.
- [ ] The native app on the phone signs in over plain HTTP (a request with no `Origin` from a device in `--device`). A phone that is not in the list gets 403 before its sign-in is read.
- [ ] After a change of the Mac's address, the phone signs in again (the key store has one entry for each server URL).

## 9. A release app beside the dev server

- [ ] A release binary of the fixture (`e2e-native/build-binaries.sh ios`) is on the simulator or on the phone. Start `ferrobase dev --app e2e-native/fixture --data /tmp/5e-data --native ios --port 8081` beside it. Open the release app: it starts from its embedded bundle (the screen shows the label of the embedded bundle), it asks the server for no bundle (the log has no `bundle` event), and `curl -i http://127.0.0.1:8081/ota/v1/production/hbc-99` gives `404` (a dev server serves no update). The release app does not load the dev bundle.

## 10. Clean-up

- [ ] `ferrobase dev trust --remove` ran, the profile is off both phones, and `/tmp/5e-data` is deleted.
- [ ] Write the result at the top of the state of part 5e in `docs/specs/2026-12-10-native-dev-5e-design.md`: the date, the phones, and each line that failed.
