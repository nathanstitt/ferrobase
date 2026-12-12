# Part 5c: the checklist for real phones

Date: 2026-12-11. Owner: the person who runs it. This checklist is no gate of part 5c (design, section 17, item 9; fact N7). It repeats the steps of the spike (`spike/answers2/Q7-phone-checklist.md`) with the product: the fixture's binary with the launcher patch of `ferrobase ota patch`, and `ferrobase serve` behind HTTPS. Do it on one iPhone and one Android phone.

Write the result of each step (pass or fail, and the text on the screen) in the table at the end. Add the table to `docs/plans/2026-12-07-build-5c-ota-facts.md` (N7).

## Before you start

- The Mac and the phones must reach the server by its HTTPS name. Use a host name with a certificate that the phones trust with no change (a public certificate, for example from a reverse proxy with Let's Encrypt). Do not use plain HTTP: a release binary refuses it on both platforms, and `connectUpdates` refuses `http:` to a public name.
- iPhone: Developer Mode on. Settings > Display & Brightness > Auto-Lock > Never (for the session). Xcode with a signing team.
- Android: USB debugging on (Settings > About phone > tap "Build number" 7 times; then Developer options > USB debugging). Also "Stay awake" on.
- In the repository: `tools/build-hermesc.sh`, `cargo build --release -p ferrobase`, and `pnpm install --frozen-lockfile` in `e2e-native/fixture` and in `example`.
- `ferrobase ota patch --app e2e-native/fixture --check` prints `ok`.

## 1. The server

1. On the server machine, put a reverse proxy with HTTPS in front of port 8080 (for example Caddy: `ota.example.org { reverse_proxy 127.0.0.1:8080 }`). The proxy must pass each path below `/ota/v1` and `/ws` with no change.
2. Build a bundle of each platform with the fingerprint of the binary (step 2 gives the binary):
   ```
   RV=$(./target/release/ferrobase fingerprint --app e2e-native/fixture --platform ios)
   ./target/release/ferrobase build-native --app e2e-native/fixture --platform ios --fingerprint "$RV" --out /tmp/phone-a-ios
   ```
   Do the same for `android`. Build a second bundle B of each platform after a small change of a text in `e2e-native/fixture/app/index.tsx` (write `B` in the title), into `/tmp/phone-b-<platform>`. Undo the change after the build.
3. iOS: register the binary's link-set record (step 2, item 5): `./target/release/ferrobase ota register --data /tmp/phone-data --fingerprint <iOS fingerprint> --record <the record file>`.
4. Start the server with bundle A: `./target/release/ferrobase serve --app example --data /tmp/phone-data --port 8080 --insecure-dev-auth --prebuilt-native /tmp/phone-a-ios --prebuilt-native /tmp/phone-a-android`. The ready line names an update for each platform.
5. In the phone's browser, open `https://<name>/ota/v1/production/hbc-99/ios/<iOS fingerprint>/manifest.json`. It must show the manifest JSON with no certificate warning.

## 2. The binaries

The steps of README "Serve updates to native apps", "The binary", for a device build:

- iOS: `e2e-native/build-binaries.sh ios` builds for the simulator. For the iPhone, open `e2e-native/fixture/ios` in Xcode after that script ran `one prebuild`, set your team, select the iPhone, and build the scheme in the Release configuration. Copy the bundle E (`build-native` of the unchanged source) and the output of `ota embed --record-out <file>` into the app as the script does (`prepare_binary` in `e2e-native/lib/ios.sh`). Keep the record file for step 1.3.
- Android: `e2e-native/build-binaries.sh android` builds `e2e-native/bin/fixture-release.apk`. Install it with `adb install -r e2e-native/bin/fixture-release.apk`.

## 3. The steps (each phone)

| # | Do | Expect |
|---|---|---|
| 1 | Install the binary clean (delete the app first). Start it. | The "connect to server" screen (`no-server`). |
| 2 | Open the link `ferrobasefixture:///?server=https://<name>` (for example from a note or a message). The fixture confirms the server with no UI (a product app asks the user). | The app downloads A, starts it, and shows `ota:current`. The server log has one request of A's launch file. |
| 3 | On the server: `ferrobase ota publish --data /tmp/phone-data --bundle /tmp/phone-b-<platform>`. Stop the app and start it. | The app starts B (the title has `B`). |
| 4 | `ferrobase ota rollback --data /tmp/phone-data --platform <platform>`. Stop the app and start it. | The app starts A again, with no download (no request of an asset in the server log). |
| 5 | Stop the server. Stop the app and start it. | The app opens with `offline` and `usable: true` (the screens are open). |
| 6 | Start the server again. `ferrobase ota retire --data /tmp/phone-data --platform <platform> --fingerprint <fingerprint>`. Stop the app and start it. | The "Update the app" screen (`refused`, `update_app`, 426). Publish A again (`ota publish --id <A>`) after the step. |
| 7 | In the app, disconnect (the fixture's link `ferrobasefixture:///?disconnect=1`). Stop the app and start it. | The "connect to server" screen, and the embedded bundle E runs (`embedded=true` in the app log). |
| 8 | Put the phone in airplane mode for one minute while the app is in the background, then bring it to the foreground. | No crash; the state stays as it was, and the next foreground after the network comes back checks again. |

## 4. Optional: the App Store and Google Play review

Not part of this checklist. The design accepts the risk (design: "accepted risk"). Record any message of a review here.

## Results

| Step | iPhone (model, iOS) | Android phone (model, Android) |
|---|---|---|
| 1 | | |
| 2 | | |
| 3 | | |
| 4 | | |
| 5 | | |
| 6 | | |
| 7 | | |
| 8 | | |
