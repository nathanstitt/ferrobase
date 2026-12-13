#!/usr/bin/env python3
"""android-network-config-test.py — the checks of lib/android-network-config.py (check-debug, check-release).

No device and no build: the inputs are text, in the form of `aapt2 dump xmltree`.

Usage: python3 -I e2e-native/lib/android-network-config-test.py
"""
import os
import subprocess
import sys
import tempfile

TOOL = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'android-network-config.py')

MANIFEST = """N: android=http://schemas.android.com/apk/res/android (line=2)
  E: manifest (line=2)
    A: package="org.ferrobase.e2e.fixture" (Raw: "org.ferrobase.e2e.fixture")
      E: application (line=61)
        A: http://schemas.android.com/apk/res/android:label(0x01010001)=@0x7f140000
%s        A: http://schemas.android.com/apk/res/android:allowBackup(0x01010280)=false
          E: activity (line=70)
"""
WITH_CONFIG = '        A: http://schemas.android.com/apk/res/android:networkSecurityConfig(0x01010527)=@0x7f150005\n'

RELEASE_XML = """E: network-security-config (line=14)
    E: domain-config (line=15)
      A: cleartextTrafficPermitted=true
        E: domain (line=16)
          A: includeSubdomains=false
            T: '10.0.2.2'
        E: domain (line=17)
          A: includeSubdomains=false
            T: 'localhost'
"""
DEBUG_XML = """E: network-security-config (line=5)
    E: base-config (line=6)
      A: cleartextTrafficPermitted=true
        E: trust-anchors (line=7)
          E: certificates (line=8)
            A: src="system" (Raw: "system")
          E: certificates (line=9)
            A: src="user" (Raw: "user")
"""
CLEARTEXT_NO_USER_XML = DEBUG_XML.replace('            A: src="user" (Raw: "user")\n', '            A: src="system" (Raw: "system")\n')
USER_NO_CLEARTEXT_XML = DEBUG_XML.replace('cleartextTrafficPermitted=true', 'cleartextTrafficPermitted=false')
# The release file with a user anchor added to one domain: it trusts user CAs in production.
RELEASE_USER_XML = RELEASE_XML.replace(
    "            T: 'localhost'\n",
    "            T: 'localhost'\n        E: trust-anchors (line=18)\n          E: certificates (line=19)\n            A: src=\"user\" (Raw: \"user\")\n",
)
# A base-config that keeps the platform default (no attribute) with only the system CAs is no debug config either.
PLAIN_BASE_XML = """E: network-security-config (line=5)
    E: base-config (line=6)
      E: trust-anchors (line=7)
        E: certificates (line=8)
          A: src="system" (Raw: "system")
"""

PASSED = 0
FAILED = 0


def run(command, manifest, xml):
    with tempfile.TemporaryDirectory() as work:
        paths = []
        for name, text in (('manifest.txt', manifest), ('network.txt', xml)):
            path = os.path.join(work, name)
            with open(path, 'w', encoding='utf-8') as handle:
                handle.write(text)
            paths.append(path)
        done = subprocess.run([sys.executable, '-I', TOOL, command, *paths], capture_output=True, text=True)
    return done.returncode, done.stderr


def expect(name, command, manifest, xml, code, message=None):
    global PASSED, FAILED
    got, stderr = run(command, manifest, xml)
    good = got == code and (message is None or message in stderr)
    if good:
        PASSED += 1
        print(f'  ok   {name}')
    else:
        FAILED += 1
        print(f'  FAIL {name}: exit {got} (want {code}), stderr: {stderr.strip()!r}')


with_config = MANIFEST % WITH_CONFIG
no_config = MANIFEST % ''

expect('check-debug accepts clear text for each host and the user CAs', 'check-debug', with_config, DEBUG_XML, 0)
expect('check-debug refuses the release file', 'check-debug', with_config, RELEASE_XML, 1, 'base-config')
expect('check-debug refuses a base config with no user anchor', 'check-debug', with_config, CLEARTEXT_NO_USER_XML, 1, 'user')
expect('check-debug refuses a base config with clear text off', 'check-debug', with_config, USER_NO_CLEARTEXT_XML, 1, 'clear text')
expect('check-debug refuses a base config with the platform default', 'check-debug', with_config, PLAIN_BASE_XML, 1, 'clear text')
expect('check-debug refuses a manifest with no config', 'check-debug', no_config, DEBUG_XML, 1, 'networkSecurityConfig')

expect('check-release accepts the file of the fixture', 'check-release', with_config, RELEASE_XML, 0)
expect('release manifest has no debug network config: clear text for each host', 'check-release', with_config, DEBUG_XML, 1, 'debug network config')
expect('release manifest has no debug network config: user anchor', 'check-release', with_config, RELEASE_USER_XML, 1, 'user')
expect('check-release refuses a manifest with no config', 'check-release', no_config, RELEASE_XML, 1, 'networkSecurityConfig')

print(f'{PASSED} checks ok, {FAILED} failed')
sys.exit(1 if FAILED else 0)
