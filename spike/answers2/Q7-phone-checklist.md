# Q7: checklist for the phone session

Updated 2026-12-05. In development the app talks to the update server on the local network over plain HTTP. You do not install a certificate on a phone. The dev TLS steps are in the optional section at the end.

All commands run in a normal terminal, in `/Users/nas/code/ferrobase/spike`. When the script needs a tap, it stops with a line that starts with `>>> PERSON:`. Do the tap. Then push Enter in the terminal.

## Before you start

- The Mac and the phone must be on the same Wi-Fi network. The network must let devices connect to each other. A guest network often blocks this.
- Close the Android emulator and disconnect other phones. The script needs exactly one device.
- iPhone: Developer Mode on. Settings > Display & Brightness > Auto-Lock > Never (for the session).
- Android: USB debugging on (Settings > About phone > tap "Build number" 7 times; then Developer options > USB debugging). Also "Stay awake" on.

## iPhone (about 15 minutes)

The signed binary of 2026-12-05 (`reference/bin/Fixture-phone.app`) works for HTTP. You do not need Xcode again. The script installs the same binary again, so the copy on the phone can stay.

1. Connect the iPhone with the cable. Unlock it.
2. Run:
   ```
   scripts/t8-phone.sh ios
   ```
3. If the iPhone asks "Fixture would like to find and connect to devices on your local network", tap Allow. Push Enter. (If it does not ask, push Enter.)
4. Do not touch the phone for about 10 minutes. Keep it unlocked.
5. The script asks y/n about the refusal screen. Look at the iPhone. If it shows "This server has no bundle for this app binary…", type `y`. Else type `n`.
6. The last line must be `== ios (device, HTTP): 0 failed assertion(s)`. The results are in `/tmp/spike2-t8-ios-device/`.

## Android phone (about 15 minutes)

1. Connect the phone. Unlock it. Tap "Allow USB debugging" (tick "Always allow from this computer").
2. Run:
   ```
   scripts/t8-phone.sh android
   ```
3. Do not touch the phone for about 10 minutes. Keep the screen on. You do not need a PIN or a CA.
4. The last line must be `== android (device, HTTP): 0 failed assertion(s)`. The results are in `/tmp/spike2-t8-android-device/`.

## After the session

Tell the agent that the run is done. The agent reads the result folders and completes Q7.

## When a step fails

| What you see | What to do |
|---|---|
| `need exactly one connected iPhone` | Unlock the iPhone. Tap Trust. Disconnect other iPhones and iPads. Run again. |
| `need exactly one Android device` | Tap "Allow USB debugging". Use a data cable. `adb devices` must show `device`, not `unauthorized`. Close the emulator. |
| `port … is in use` | An old run is still active. Close its terminal, or run `pkill -f update-server.py`. |
| `The server got no request` | The phone cannot reach the Mac. In the phone's browser, open the page address that the script printed (`http://<Mac address>:8080/`). If it does not open, the network blocks device-to-device traffic. Use another Wi-Fi network, or put the Mac on the iPhone's hotspot. |
| `the app's log is not captured, or the app did not start` | The script stops before the update steps. Tell the agent the folder name. |
| iPhone: `launch failed` | Unlock the phone. Check Developer Mode. Run the same part again. |
| iPhone: "Untrusted Developer" | Settings > General > VPN & Device Management > the Apple Development profile > Trust. |
| One part fails | Run only that part again after `install`, for example `scripts/t8-phone.sh android install,prime,updates`. Parts: `install`, `prime`, `updates`, `refusal`, `starttime`. |

## Optional: dev TLS (`--tls`)

Use this only to test HTTPS with the dev CA. Put `--tls` after the platform: `scripts/t8-phone.sh ios --tls`, `scripts/t8-phone.sh android --tls`. The results go to `/tmp/spike2-t8-<platform>-device-tls/`. The phone must trust the dev CA first:

- iPhone (the script stops for it):
  1. In Safari, open the page address that the script printed. Tap "1. The dev CA". Tap Allow. Tap Close.
  2. Settings > General > VPN & Device Management > "Ferrobase spike dev CA (charlie-brown)" > Install. Enter the passcode. Tap Install.
  3. Settings > General > About > Certificate Trust Settings. Turn on "Ferrobase spike dev CA (charlie-brown)". This switch is necessary. Without it the app gets "The certificate for this server is invalid" (seen on 2026-12-05).
  4. In Safari, tap link 4 on the page. It must open with no certificate warning. Push Enter.
- Android: the phone needs a screen lock PIN. The script copies the CA to the Download folder. Settings > Security & privacy > More security & privacy > Encryption & credentials > Install a certificate > CA certificate > INSTALL ANYWAY > PIN > `ferrobase-dev-ca.cer`. With `--tls` the script installs `fixture-phone-tls.apk` (clear text off).
- To remove the CA later: iPhone: Settings > General > VPN & Device Management > the profile > Remove Profile. Android: Encryption & credentials > Trusted credentials > User > the CA > Uninstall.
