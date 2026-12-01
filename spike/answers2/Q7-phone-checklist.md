# Q7: checklist for the phone session

Use this list for the hour with the two phones. Do the steps in this order. Each step gives the command, what you must tap, and the time.

## Bring

- The iPhone ("RedBaron") and its USB-C cable.
- One Android phone and its USB cable. The cable must carry data, not only power.
- Both phones on the same Wi-Fi network as the Mac. The Mac uses `10.10.50.x` today. The network must let devices connect to each other. A guest network often blocks this.
- iPhone: Developer Mode is on (Xcode saw `developerModeStatus: enabled` on 2026-12-01). If it is off: Settings > Privacy & Security > Developer Mode > On. The phone restarts. Then confirm "Turn On".
- iPhone: Settings > Display & Brightness > Auto-Lock > Never (for the hour).
- Android: Settings > About phone > tap "Build number" 7 times. Then Settings > System > Developer options > USB debugging: on. Also turn on "Stay awake".
- Android: a screen lock PIN. Android does not install a CA certificate without one.

## Before the hour (at the Mac, 5 to 15 minutes, no Android phone needed)

1. **Sign in to Xcode again.** The iPhone binary is not signed yet. Xcode's session for the Apple account is no longer valid. The build gave this error:
   `Unable to log in with account '…'. The login details for account '…' were rejected.`
   and then `No profiles for 'org.ferrobase.spike.fixture' were found`.
   Do this: open Xcode > Settings > Accounts. Select the Apple account. Sign in again. The team must be `YSNF4RS6C2`.
2. **Sign the iPhone binary.** In a terminal (not in an agent sandbox):
   ```
   cd /Users/nas/code/ferrobase/spike
   scripts/t8-build-ios.sh device
   ```
   It builds on the kept build output and signs the app. The last lines must show `codesign: valid`, `TeamIdentifier=YSNF4RS6C2` and the path `reference/bin/Fixture-phone.app`. Time: 2 to 12 minutes (not measured: the first try stopped at the sign-in).
   - If you see `No profiles … were found` again: connect the iPhone with the cable, unlock it, and run the command again. Automatic signing can then register the phone.
   - If you see `bundle identifier … is not available`: another team uses the id. Tell the agent. The agent changes the id and builds again (about 12 minutes).

## The hour

All commands run in a normal terminal, in `/Users/nas/code/ferrobase/spike`. Each command stops with a line that starts with `>>> PERSON:` when it needs a tap. Do the tap. Then push Enter in the terminal.

### iPhone (about 20 minutes)

3. Connect the iPhone with the cable. Unlock it. If it asks "Trust This Computer?", tap Trust and enter the passcode. (1 minute)
4. Run:
   ```
   scripts/t8-phone.sh ios
   ```
   The script checks that exactly one iPhone is connected. It starts the HTTPS update servers and a small web page on the Mac. It prints the address, for example `http://10.10.50.159:8080/`.
5. **Trust the dev CA** (the script stops; 4 minutes):
   1. On the iPhone, open Safari. Type the address that the script printed (`http://<Mac address>:8080/`).
   2. Tap "1. The dev CA". Tap Allow. Safari says "Profile Downloaded". Tap Close.
      Another way: AirDrop the file `spike/dev-tls/ca.cer` from the Mac to the iPhone.
   3. Settings > General > VPN & Device Management > "Ferrobase spike dev CA (charlie-brown)" > Install. Enter the passcode. Tap Install again.
   4. Settings > General > About > Certificate Trust Settings. Turn on "Ferrobase spike dev CA (charlie-brown)". Tap Continue.
   5. In Safari, tap link 4 on the page. It must open with no certificate warning. (It shows a short JSON text or "update-app".)
   6. Push Enter in the terminal.
6. The script installs the app (1 minute). Then it opens the app.
7. **Local network** (the script stops): the iPhone asks "Fixture would like to find and connect to devices on your local network". Tap Allow. Push Enter.
8. The script now runs with no taps for about 10 minutes: the update steps 1 to 7, the refusal, and 10 cold starts. Keep the phone unlocked. Do not touch the app.
9. **The refusal screen** (the script asks y/n): look at the iPhone. If it shows "This server has no bundle for this app binary…", type `y`. Else type `n`.
10. The last line is `== ios (device): 0 failed assertion(s)`. The results are in `/tmp/spike2-t8-ios-device/`.

### Android phone (about 15 minutes)

11. Connect the Android phone. Unlock it. Tap "Allow USB debugging" (tick "Always allow from this computer"). (1 minute)
12. Run:
    ```
    scripts/t8-phone.sh android
    ```
13. **Trust the dev CA** (the script copies the file to the phone's Download folder, then stops; 3 minutes):
    Settings > Security & privacy > More security & privacy > Encryption & credentials > Install a certificate > CA certificate > INSTALL ANYWAY > enter the PIN > Downloads > `ferrobase-dev-ca.cer`.
    (The names can be different on your phone. Search Settings for "CA certificate".)
    Check: Encryption & credentials > Trusted credentials > User shows "Ferrobase spike dev CA (charlie-brown)". Push Enter.
14. The script runs with no taps for about 10 minutes. Keep the screen on.
15. The last line is `== android (device): 0 failed assertion(s)`. The results are in `/tmp/spike2-t8-android-device/`.

### After the hour (2 minutes)

16. Tell the agent that the run is done. The agent reads the two result folders and writes Q7.
17. You can remove the CA from the phones:
    - iPhone: Settings > General > VPN & Device Management > the profile > Remove Profile.
    - Android: Encryption & credentials > Trusted credentials > User > the CA > Uninstall.

## When a step fails

| What you see | What to do |
|---|---|
| `need exactly one connected iPhone` | Unlock the iPhone. Tap Trust. Disconnect other iPhones and iPads. Run again. |
| `need exactly one Android device` | Tap "Allow USB debugging" on the phone. Use a data cable. Run `adb devices`: the phone must show `device`, not `unauthorized`. Close the Android emulator. |
| `no binary …/Fixture-phone.app` | Do steps 1 and 2 first. |
| `port … is in use` | An old run is still active. Close its terminal, or run `pkill -f update-server.py`. |
| `FAIL prime: no TLS failure …` and `The device did not trust the server certificate` | The phone does not trust the CA. iPhone: check step 5.4 (full trust is a separate switch). Android: check step 13. Then run `scripts/t8-phone.sh ios prime` (or `android prime`). |
| `FAIL prime: the HTTPS server got the app's report` with no TLS line | The phone cannot reach the Mac. Both must be on the same Wi-Fi. In Safari or Chrome on the phone, open `http://<Mac address>:8080/`. If it does not open, the network blocks it: use another Wi-Fi network or the iPhone's hotspot for the Mac and the Android phone. |
| iPhone: `idevicesyslog shows no app line` | Run again with the app's own log file: `LOGMODE=file scripts/t8-phone.sh ios install,prime,updates,refusal`. The start time cannot be measured in this mode. |
| iPhone: `launch failed` | Unlock the phone. Check Settings > Privacy & Security > Developer Mode. Run the same part again. |
| iPhone: the app does not open, "Untrusted Developer" | Settings > General > VPN & Device Management > the Apple Development profile > Trust. |
| A step fails once | Run only the failed part again after `install`, for example `scripts/t8-phone.sh android install,prime,updates`. Parts: `trust`, `install`, `prime`, `updates`, `refusal`, `starttime`. |
| The Mac's address changed | Nothing to do. The script makes a new server certificate. The phones keep their trust, because the CA stays the same. |
