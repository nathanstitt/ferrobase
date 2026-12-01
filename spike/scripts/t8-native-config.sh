#!/bin/sh
# t8-native-config.sh — Task 8 of spike 2: write the native config of the phone binaries into the generated projects
# fixture/ios and fixture/android (made by `one prebuild`, not in git), the way Q5 did by hand.
#   - runtimeVersion = the fingerprint (4 places: Info.plist, the embedded-manifest script in project.pbxproj,
#     strings.xml, app/build.gradle). The fingerprint covers vite.config.ts and t8-native/network_security_config.xml.
#   - the build-time update URL from vite.config.ts (Info.plist OneUpdatesURL, the Android meta-data).
#   - iOS: NSLocalNetworkUsageDescription (vite.config.ts ios.infoPlist; One's prebuild would write it at this anchor).
#   - Android: res/xml/network_security_config.xml and android:networkSecurityConfig; clear text off.
# Prints the fingerprint. Idempotent.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
F="$ROOT/fixture"
NSC="$ROOT/scripts/t8-native/network_security_config.xml"
RV=$("$ROOT/target/release/fingerprint" --app "$F" --bytecode-version 99 --native-file "$NSC" 2>/dev/null)
URL=$(sed -n "s/.*updates: { url: '\([^']*\)'.*/\1/p" "$F/vite.config.ts")
LNU=$(sed -n "s/.*NSLocalNetworkUsageDescription: '\([^']*\)'.*/\1/p" "$F/vite.config.ts")
[ -n "$RV" ] && [ -n "$URL" ] && [ -n "$LNU" ] || { echo "t8-native-config: could not read RV/URL/description" >&2; exit 1; }

python3 -I - "$F" "$RV" "$URL" "$LNU" "$NSC" <<'EOF'
import os, re, shutil, sys
f, rv, url, lnu, nsc = sys.argv[1:]
def edit(path, fn):
    p = os.path.join(f, path)
    s = open(p).read()
    t = fn(s)
    if t != s:
        open(p, 'w').write(t)
        print(f'changed {path}')
# iOS
def plist(s):
    s = re.sub(r'(<key>OneUpdatesRuntimeVersion</key>\s*<string>)[^<]*', r'\g<1>' + rv, s)
    s = re.sub(r'(<key>OneUpdatesURL</key>\s*<string>)[^<]*', r'\g<1>' + url, s)
    if '<key>NSLocalNetworkUsageDescription</key>' not in s:
        s = s.replace('\t<key>LSRequiresIPhoneOS</key>',
                      f'\t<key>NSLocalNetworkUsageDescription</key>\n\t<string>{lnu}</string>\n\t<key>LSRequiresIPhoneOS</key>')
    return s
edit('ios/Fixture/Info.plist', plist)
edit('ios/Fixture.xcodeproj/project.pbxproj', lambda s: re.sub(r'runtimeVersion: \\"[^\\"]*\\"', f'runtimeVersion: \\\\"{rv}\\\\"', s))
# Android
edit('android/app/src/main/res/values/strings.xml',
     lambda s: re.sub(r'(name="one_updates_runtime_version"[^>]*>)"[^"]*"', r'\g<1>"' + rv + '"', s))
edit('android/app/build.gradle', lambda s: re.sub(r'runtimeVersion: "[^"]*"', f'runtimeVersion: "{rv}"', s))
def manifest(s):
    s = re.sub(r'(android:name="dev.onejs.updates.url" android:value=")[^"]*', r'\g<1>' + url, s)
    s = s.replace('android:usesCleartextTraffic="true"', 'android:usesCleartextTraffic="false"')
    if 'android:networkSecurityConfig' not in s:
        s = s.replace('android:usesCleartextTraffic="false"',
                      'android:usesCleartextTraffic="false"\n      android:networkSecurityConfig="@xml/network_security_config"')
    return s
edit('android/app/src/main/AndroidManifest.xml', manifest)
os.makedirs(os.path.join(f, 'android/app/src/main/res/xml'), exist_ok=True)
dst = os.path.join(f, 'android/app/src/main/res/xml/network_security_config.xml')
if not os.path.exists(dst) or open(dst).read() != open(nsc).read():
    shutil.copyfile(nsc, dst)
    print('changed android/app/src/main/res/xml/network_security_config.xml')
EOF
# check every place
grep -q "<string>$RV</string>" "$F/ios/Fixture/Info.plist"
grep -q "<string>$URL</string>" "$F/ios/Fixture/Info.plist"
grep -q NSLocalNetworkUsageDescription "$F/ios/Fixture/Info.plist"
grep -q "runtimeVersion: \\\\\"$RV" "$F/ios/Fixture.xcodeproj/project.pbxproj"
grep -q "\"$RV\"" "$F/android/app/src/main/res/values/strings.xml"
grep -q "runtimeVersion: \"$RV\"" "$F/android/app/build.gradle"
grep -q "android:value=\"$URL\"" "$F/android/app/src/main/AndroidManifest.xml"
grep -q 'networkSecurityConfig="@xml/network_security_config"' "$F/android/app/src/main/AndroidManifest.xml"
echo "$RV"
