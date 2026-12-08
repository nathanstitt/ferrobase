#!/usr/bin/env python3
"""The host tests of the OTA spike harness (e2e-native/ota-spike.sh). No simulator, emulator or device.

    python3 -I e2e-native/lib/ota-spike-test.py [-v] [TestClass[.test]]

PublishAndServer: lib/ota-spike-publish.py writes the update of a build directory, and the spike server
(spike/scripts/update-server.py, as it is) answers each request that the patched launcher makes for it. Each
answer is compared byte for byte with a value that the test computes itself (not with the tool's code).

DryRun: ota-spike.sh in its dry-run mode (OTA_SPIKE_DRY=lib/ota-spike-dry.sh): the device, the native build and
run.sh are stand-ins; the publish tool, the spike server, the log windows and the checker are real. Each
scenario compares the lines that the owner reads (`<platform>: <fact> ok` and so on) and the exit. The device
tools (xcrun, adb, emulator, maestro, xcodebuild, cargo, pnpm) are on PATH as stand-ins that record a call and
fail: a call is a failed test.

macOS only (the log waits of assert-log.py use kqueue).
"""
import base64
import hashlib
import http.client
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
E2E = os.path.dirname(HERE)
REPO = os.path.dirname(E2E)
PUBLISH = os.path.join(HERE, 'ota-spike-publish.py')
ID_TOOL = os.path.join(REPO, 'tools', 'ota-update-id.py')
SERVER = os.path.join(REPO, 'spike', 'scripts', 'update-server.py')
SPIKE = os.path.join(E2E, 'ota-spike.sh')
DRY = os.path.join(HERE, 'ota-spike-dry.sh')

FINGERPRINT = '5e9a21c0075632d98638'
OTHER_FINGERPRINT = '0351b02325de91f4a17a'


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def b64url(data):
    return base64.urlsafe_b64encode(hashlib.sha256(data).digest()).decode('ascii').rstrip('=')


def expected_id(runtime_version, launch_hash, assets):
    """Section 6 of the design, written again here (not imported), so the tool is checked against it."""
    text = 'ferrobase-update-1\n' + runtime_version + '\n' + launch_hash + '\n'
    for path, hash_ in assets:
        text += path + '\n' + hash_ + '\n'
    return hashlib.sha256(text.encode('utf-8')).hexdigest()[:32]


def launch_bytes(label, version=99):
    """A launch file whose u32 at byte 8 is `version`, as a Hermes bytecode file has (the rest is the label)."""
    return b'\xc6\x1f\xbc\x03\xc1\x03\x19\x1f' + version.to_bytes(4, 'little') + f'launch {label}\n'.encode()


def make_bundle(directory, platform, files, fingerprint=FINGERPRINT, bytecode=99, launch='bundle.hbc',
                bundle_id='0351b02325de91f4a17a'):
    """A build-native output: the files and their native.json (the fields of NativeManifest, by name)."""
    os.makedirs(directory, exist_ok=True)
    entries = {}
    for path, data in files.items():
        full = os.path.join(directory, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, 'wb') as handle:
            handle.write(data)
        entries[path] = {'bytes': len(data), 'sha256': sha256_hex(data)}
    native = {
        'bundleId': bundle_id,
        'bytecodeVersion': bytecode,
        'files': dict(sorted(entries.items())),
        'fingerprint': fingerprint,
        'formatVersion': 1,
        'launch': launch,
        'platform': platform,
    }
    with open(os.path.join(directory, 'native.json'), 'w', encoding='utf-8') as handle:
        json.dump(native, handle, indent=2)
    return native


def expected_manifest(platform_files, fingerprint=FINGERPRINT, launch='bundle.hbc', bundle_id='0351b02325de91f4a17a',
                      launch_override=None):
    """The bytes of the manifest of section 7 for the files (compact JSON, the keys in the order of the design)."""
    launch_data = launch_override if launch_override is not None else platform_files[launch]
    launch_hash = b64url(launch_data)
    paths = sorted((p for p in platform_files if p != launch), key=lambda p: p.encode('utf-8'))
    assets = [(p, b64url(platform_files[p])) for p in paths]
    update_id = expected_id(fingerprint, launch_hash, assets)
    manifest = {
        'id': update_id,
        'createdAt': '1970-01-01T00:00:00.000Z',
        'runtimeVersion': fingerprint,
        'launchAsset': {'hash': launch_hash, 'url': f'assets/{launch_hash}', 'path': 'main.jsbundle'},
        'assets': [{'hash': h, 'url': f'assets/{h}', 'path': p} for p, h in assets],
        'metadata': {'bundleId': bundle_id, 'bytecodeVersion': 99, 'format': 1},
    }
    return update_id, json.dumps(manifest, separators=(',', ':'), ensure_ascii=False).encode('utf-8')


def free_port():
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        return probe.getsockname()[1]


IOS_FILES = {
    'bundle.hbc': launch_bytes('ios'),
    'assets/lib/z.png': b'z-image',
    'assets/lib/logo.png': b'logo-image',
    'assets/assets/marker.bmp': b'BM marker',
}
ANDROID_FILES = {
    'bundle.hbc': launch_bytes('android'),
    'drawable-mdpi/assets_pixel.png': b'pixel-1x',
    'drawable-xhdpi/assets_pixel.png': b'pixel-2x',
    'raw/assets_marker.bmp': b'BM marker',
}


class PublishAndServer(unittest.TestCase):
    """The publish tool and the spike server, on this host."""

    @classmethod
    def setUpClass(cls):
        cls.work = tempfile.mkdtemp(prefix='ota-spike-test-')
        cls.root = os.path.join(cls.work, 'root')
        os.makedirs(cls.root)
        cls.log = os.path.join(cls.work, 'server.log')
        open(cls.log, 'w').close()
        cls.port = free_port()
        cls.server = subprocess.Popen(
            [sys.executable, '-I', SERVER, '--root', cls.root, '--port', str(cls.port), '--log', cls.log],
            stderr=subprocess.PIPE, text=True)
        # The server writes this line after it has bound the port: the event that it can answer.
        line = cls.server.stderr.readline()
        if not line.startswith('update-server: '):
            cls.server.kill()
            raise RuntimeError(f'the spike server did not start: {line!r}')

    @classmethod
    def tearDownClass(cls):
        cls.server.terminate()
        cls.server.wait()
        cls.server.stderr.close()
        shutil.rmtree(cls.work)

    def bundle(self, name, platform, files, **options):
        directory = os.path.join(self.work, name)
        shutil.rmtree(directory, ignore_errors=True)
        make_bundle(directory, platform, files, **options)
        return directory

    def publish(self, directory, *extra, ok=True):
        result = subprocess.run([sys.executable, '-I', PUBLISH, *extra, directory, self.root],
                                capture_output=True, text=True)
        if ok:
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertRegex(result.stdout, r'^[0-9a-f]{32}\n$')
        return result

    def get(self, path, method='GET'):
        """One request with the path as given (no normalisation), on a new connection, as the launcher makes it."""
        connection = http.client.HTTPConnection('127.0.0.1', self.port)
        try:
            connection.request(method, path)
            answer = connection.getresponse()
            return answer.status, dict(answer.getheaders()), answer.read()
        finally:
            connection.close()

    def log_lines(self):
        with open(self.log, encoding='utf-8') as handle:
            return handle.read().splitlines()

    def assert_logged(self, path, status, size):
        pattern = re.compile(rf'^\d{{4}}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{{3}}Z GET {re.escape(path)} {status} {size} \d+ms$')
        self.assertTrue(any(pattern.match(line) for line in self.log_lines()),
                        f'no server log line for GET {path} {status} {size}: {self.log_lines()[-5:]}')

    def test_help_prints_the_usage(self):
        result = subprocess.run([sys.executable, '-I', PUBLISH, '--help'], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0)
        self.assertIn('usage: ota-spike-publish.py [--bytecode <m>] <native build directory> <server root>', result.stdout)

    def test_the_manifest_is_the_bytes_of_section_7(self):
        directory = self.bundle('ios-a', 'ios', IOS_FILES)
        result = self.publish(directory)
        want_id, want_bytes = expected_manifest(IOS_FILES)
        self.assertEqual(result.stdout.strip(), want_id)
        with open(os.path.join(self.root, 'hbc-99', 'ios', FINGERPRINT, 'manifest.json'), 'rb') as handle:
            self.assertEqual(handle.read(), want_bytes)
        # The id is the one that build-binaries.sh writes into the binary for the same directory.
        tool = subprocess.run([sys.executable, '-I', ID_TOOL, directory], capture_output=True, text=True, check=True)
        self.assertEqual(tool.stdout.strip(), want_id)

    def test_the_server_answers_the_manifest_and_each_asset(self):
        directory = self.bundle('ios-b', 'ios', IOS_FILES)
        self.publish(directory)
        _, want_bytes = expected_manifest(IOS_FILES)
        base = f'/hbc-99/ios/{FINGERPRINT}/'
        # One's launcher: GET <url>/<platform>/<runtimeVersion>/manifest.json, with <url> = <server>/hbc-<n> (F1).
        status, headers, body = self.get(base + 'manifest.json')
        self.assertEqual((status, headers['Content-Type'], body), (200, 'application/json', want_bytes))
        self.assertEqual(headers['Content-Length'], str(len(want_bytes)))
        self.assert_logged(base + 'manifest.json', 200, len(want_bytes))
        manifest = json.loads(body)
        manifest_url = f'http://127.0.0.1:{self.port}{base}manifest.json'
        served = {}
        for asset in [manifest['launchAsset'], *manifest['assets']]:
            # An asset URL is relative to the manifest URL (F4).
            url = urllib.parse.urlsplit(urllib.parse.urljoin(manifest_url, asset['url']))
            status, headers, data = self.get(url.path)
            self.assertEqual((status, headers['Content-Type']), (200, 'application/octet-stream'), asset)
            self.assertEqual(b64url(data), asset['hash'])
            self.assert_logged(url.path, 200, len(data))
            served[asset['path']] = data
        want = {('main.jsbundle' if p == 'bundle.hbc' else p): d for p, d in IOS_FILES.items()}
        self.assertEqual(served, want)

    def test_android_keeps_the_resource_paths(self):
        directory = self.bundle('android-a', 'android', ANDROID_FILES)
        result = self.publish(directory)
        want_id, want_bytes = expected_manifest(ANDROID_FILES)
        self.assertEqual(result.stdout.strip(), want_id)
        status, _, body = self.get(f'/hbc-99/android/{FINGERPRINT}/manifest.json')
        self.assertEqual((status, body), (200, want_bytes))
        self.assertEqual([a['path'] for a in json.loads(body)['assets']],
                         ['drawable-mdpi/assets_pixel.png', 'drawable-xhdpi/assets_pixel.png', 'raw/assets_marker.bmp'])

    def test_a_fingerprint_with_no_directory_is_426(self):
        path = f'/hbc-99/ios/{OTHER_FINGERPRINT}/manifest.json'
        status, headers, body = self.get(path)
        want = ('{"error": "update-app", "bytecodeVersion": "99", "fingerprint": "' + OTHER_FINGERPRINT + '", '
                '"message": "This server has no bundle for this app binary. Install the current version of the app."}'
                ).encode()
        self.assertEqual((status, headers['Content-Type'], body), (426, 'application/json', want))
        self.assert_logged(path, 426, len(want))
        # Another bytecode version of a published fingerprint is also no directory.
        self.publish(self.bundle('ios-c', 'ios', IOS_FILES))
        status, _, body = self.get(f'/hbc-98/ios/{FINGERPRINT}/manifest.json')
        self.assertEqual(status, 426)
        self.assertEqual(json.loads(body)['bytecodeVersion'], '98')

    def test_an_absent_asset_and_the_root_are_404(self):
        self.publish(self.bundle('ios-d', 'ios', IOS_FILES))
        path = f'/hbc-99/ios/{FINGERPRINT}/assets/{"A" * 43}'
        status, headers, body = self.get(path)
        self.assertEqual((status, headers['Content-Type'], body), (404, 'text/plain', b''))
        self.assert_logged(path, 404, 0)
        # The runner's first request, whose log line says that the server answers (ota-spike.sh).
        status, _, body = self.get('/')
        self.assertEqual((status, body), (404, b''))
        self.assert_logged('/', 404, 0)

    def test_a_dot_dot_path_is_400(self):
        path = f'/hbc-99/ios/{FINGERPRINT}/../../../etc/passwd'
        status, headers, body = self.get(path)
        self.assertEqual((status, headers['Content-Type'], body), (400, 'text/plain', b''))
        self.assert_logged(path, 400, 0)

    def test_a_publish_replaces_the_update_of_the_pair(self):
        first = {'bundle.hbc': launch_bytes('first'), 'assets/one.png': b'one'}
        second = {'bundle.hbc': launch_bytes('second'), 'assets/two.png': b'two'}
        root_pair = os.path.join(self.root, 'hbc-99', 'ios', OTHER_FINGERPRINT)
        self.publish(self.bundle('ios-first', 'ios', first, fingerprint=OTHER_FINGERPRINT))
        result = self.publish(self.bundle('ios-second', 'ios', second, fingerprint=OTHER_FINGERPRINT))
        want_id, want_bytes = expected_manifest(second, fingerprint=OTHER_FINGERPRINT)
        self.assertEqual(result.stdout.strip(), want_id)
        status, _, body = self.get(f'/hbc-99/ios/{OTHER_FINGERPRINT}/manifest.json')
        self.assertEqual((status, body), (200, want_bytes))
        self.assertEqual(sorted(os.listdir(os.path.join(root_pair, 'assets'))),
                         sorted([b64url(second['bundle.hbc']), b64url(b'two')]))
        # No temporary directory is left beside the pairs.
        self.assertEqual([n for n in os.listdir(os.path.dirname(root_pair)) if not re.fullmatch('[0-9a-f]{20}', n)], [])

    def test_bytecode_option_changes_only_the_launch_header(self):
        directory = self.bundle('ios-98', 'ios', IOS_FILES, fingerprint=OTHER_FINGERPRINT)
        plain = self.publish(directory).stdout.strip()
        result = self.publish(directory, '--bytecode', '98')
        changed = bytearray(IOS_FILES['bundle.hbc'])
        changed[8:12] = (98).to_bytes(4, 'little')
        want_id, want_bytes = expected_manifest(IOS_FILES, fingerprint=OTHER_FINGERPRINT, launch_override=bytes(changed))
        self.assertEqual(result.stdout.strip(), want_id)
        self.assertNotEqual(want_id, plain)
        status, _, body = self.get(f'/hbc-99/ios/{OTHER_FINGERPRINT}/manifest.json')
        self.assertEqual((status, body), (200, want_bytes))
        manifest = json.loads(body)
        self.assertEqual(manifest['metadata']['bytecodeVersion'], 99)
        status, _, data = self.get(f'/hbc-99/ios/{OTHER_FINGERPRINT}/{manifest["launchAsset"]["url"]}')
        self.assertEqual((status, data), (200, bytes(changed)))
        # The build directory is not changed.
        with open(os.path.join(directory, 'bundle.hbc'), 'rb') as handle:
            self.assertEqual(handle.read(), IOS_FILES['bundle.hbc'])

    def test_refusals_of_the_tool(self):
        cases = [
            ('plain', dict(bytecode=None, launch='bundle.js'), {'bundle.js': b'var a=1;'}, 'plain JavaScript'),
            ('nofp', dict(fingerprint=None), IOS_FILES, 'no fingerprint'),
        ]
        for name, options, files, text in cases:
            with self.subTest(name):
                result = self.publish(self.bundle(f'bad-{name}', 'ios', files, **options), ok=False)
                self.assertEqual(result.returncode, 1)
                self.assertIn(text, result.stderr)
        # A file that differs from native.json (a stale or changed build directory).
        directory = self.bundle('bad-changed', 'ios', IOS_FILES)
        with open(os.path.join(directory, 'assets/lib/z.png'), 'wb') as handle:
            handle.write(b'changed')
        result = self.publish(directory, ok=False)
        self.assertEqual(result.returncode, 1)
        self.assertIn('assets/lib/z.png', result.stderr)
        result = self.publish(self.bundle('bad-bc', 'ios', IOS_FILES), '--bytecode', '4294967296', ok=False)
        self.assertNotEqual(result.returncode, 0)
        result = subprocess.run([sys.executable, '-I', PUBLISH, os.path.join(self.work, 'absent'), self.root],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn('error:', result.stderr)


# ---------------------------------------------------------------------------------------------------------------
# The cleartext setting of the Android binary (lib/android-cleartext.py, used by build-binaries.sh).

CLEARTEXT = os.path.join(HERE, 'android-cleartext.py')
# The application element of React Native's template (@react-native-community/template 0.88), as One's prebuild
# writes it.
TEMPLATE_MANIFEST = '''<manifest xmlns:android="http://schemas.android.com/apk/res/android">

    <uses-permission android:name="android.permission.INTERNET" />

    <application
      android:name=".MainApplication"
      android:label="@string/app_name"
      android:allowBackup="false"
      android:theme="@style/AppTheme"
      android:usesCleartextTraffic="${usesCleartextTraffic}"
      android:supportsRtl="true">
      <activity
        android:name=".MainActivity"
        android:exported="true">
      </activity>
    </application>
</manifest>
'''
# The form of `aapt2 dump xmltree --file AndroidManifest.xml <apk>` (build-tools 37.0.0).
TREE = '''N: android=http://schemas.android.com/apk/res/android (line=1)
  E: manifest (line=1)
    A: package="org.ferrobase.e2e.fixture" (Raw: "org.ferrobase.e2e.fixture")
      E: uses-permission (line=2)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.permission.INTERNET" (Raw: "android.permission.INTERNET")
      E: application (line=3)
        A: http://schemas.android.com/apk/res/android:label(0x01010001)="t" (Raw: "t")
        A: http://schemas.android.com/apk/res/android:usesCleartextTraffic(0x010104ec)={value}
          E: activity (line=9)
            A: http://schemas.android.com/apk/res/android:exported(0x01010010)=true
'''


class AndroidCleartext(unittest.TestCase):
    def setUp(self):
        self.work = tempfile.mkdtemp(prefix='ota-cleartext-')

    def tearDown(self):
        shutil.rmtree(self.work)

    def run_tool(self, *args):
        return subprocess.run([sys.executable, '-I', CLEARTEXT, *args], capture_output=True, text=True)

    def write(self, name, text):
        path = os.path.join(self.work, name)
        with open(path, 'w', encoding='utf-8') as handle:
            handle.write(text)
        return path

    def read(self, path):
        with open(path, encoding='utf-8') as handle:
            return handle.read()

    def test_set_replaces_the_placeholder_of_the_template(self):
        path = self.write('a.xml', TEMPLATE_MANIFEST)
        self.assertEqual(self.run_tool('set', path).returncode, 0)
        self.assertEqual(self.read(path), TEMPLATE_MANIFEST.replace('"${usesCleartextTraffic}"', '"true"'))

    def test_set_adds_the_attribute(self):
        path = self.write('b.xml', TEMPLATE_MANIFEST.replace('      android:usesCleartextTraffic="${usesCleartextTraffic}"\n', ''))
        self.assertEqual(self.run_tool('set', path).returncode, 0)
        text = self.read(path)
        self.assertIn('<application android:usesCleartextTraffic="true"\n      android:name=".MainApplication"', text)
        self.assertEqual(text.count('usesCleartextTraffic'), 1)

    def test_set_replaces_false(self):
        path = self.write('c.xml', TEMPLATE_MANIFEST.replace('${usesCleartextTraffic}', 'false'))
        self.assertEqual(self.run_tool('set', path).returncode, 0)
        self.assertEqual(self.read(path), TEMPLATE_MANIFEST.replace('"${usesCleartextTraffic}"', '"true"'))

    def test_set_fails_with_no_application_element(self):
        for name, text in [('none', '<manifest xmlns:android="http://schemas.android.com/apk/res/android"/>\n'),
                           ('two', TEMPLATE_MANIFEST.replace('</manifest>', '<application/></manifest>')),
                           ('prefix', TEMPLATE_MANIFEST.replace('<application', '<applicationX').replace('</application>', '</applicationX>'))]:
            with self.subTest(name):
                path = self.write(f'{name}.xml', text)
                result = self.run_tool('set', path)
                self.assertEqual(result.returncode, 1)
                self.assertIn('<application> elements, not one', result.stderr)
                self.assertEqual(self.read(path), text)

    def test_check_reads_the_application_element_of_the_tree(self):
        self.assertEqual(self.run_tool('check', self.write('t.txt', TREE.format(value='true'))).returncode, 0)
        self.assertEqual(self.run_tool('check', self.write('f.txt', TREE.format(value='false'))).returncode, 1)
        absent = '\n'.join(l for l in TREE.splitlines() if 'usesCleartextTraffic' not in l) + '\n'
        self.assertEqual(self.run_tool('check', self.write('a.txt', absent)).returncode, 1)
        # The attribute on a child element is not the application's.
        child = absent + '            A: http://schemas.android.com/apk/res/android:usesCleartextTraffic(0x010104ec)=true\n'
        self.assertEqual(self.run_tool('check', self.write('c.txt', child)).returncode, 1)


# ---------------------------------------------------------------------------------------------------------------
# The dry run of ota-spike.sh.

FACTS = ['N1', 'N2', 'N3 throws', 'N3 again', 'N3 killed', 'N6']
EXPECTED_ALL = 38
POISON = ['xcrun', 'adb', 'emulator', 'maestro', 'xcodebuild', 'cargo', 'pnpm', 'pod', 'gradle', 'plutil', 'codesign',
          'aapt2', 'apksigner', 'zipalign']


class DryRun(unittest.TestCase):
    """ota-spike.sh with its device functions replaced (lib/ota-spike-dry.sh)."""

    def setUp(self):
        self.work = tempfile.mkdtemp(prefix='ota-spike-dry-')
        self.poison = os.path.join(self.work, 'poison')
        os.makedirs(os.path.join(self.poison, 'sdk', 'platform-tools'))
        self.poison_log = os.path.join(self.work, 'poison.log')
        for tool in POISON:
            for where in (self.poison, os.path.join(self.poison, 'sdk', 'platform-tools')):
                path = os.path.join(where, tool)
                with open(path, 'w') as handle:
                    handle.write(f'#!/bin/sh\necho "{tool} $*" >> "{self.poison_log}"\nexit 97\n')
                os.chmod(path, 0o755)
        # The tool check of ota-spike.sh is not replaced: it reads JAVA_HOME's release file and finds Maestro.
        self.jdk = os.path.join(self.work, 'jdk')
        os.makedirs(self.jdk)
        with open(os.path.join(self.jdk, 'release'), 'w') as handle:
            handle.write('JAVA_VERSION="17.0.12"\n')

    def tearDown(self):
        shutil.rmtree(self.work)

    def run_spike(self, scenario, *platforms):
        if scenario == 'no-tool':
            os.remove(os.path.join(self.poison, 'maestro'))
        env = {
            'PATH': f'{self.poison}:/usr/bin:/bin',
            'HOME': self.work,
            'TMPDIR': self.work,
            'ANDROID_HOME': os.path.join(self.poison, 'sdk'),
            'JAVA_HOME': self.jdk,
            'OTA_SPIKE_DRY': DRY,
            'OTA_SPIKE_DRY_SCENARIO': scenario,
            'OTA_SPIKE_OUT': os.path.join(self.work, 'out'),
        }
        result = subprocess.run(['/bin/bash', SPIKE, *platforms], capture_output=True, text=True, env=env)
        if os.path.exists(self.poison_log):
            with open(self.poison_log) as handle:
                self.fail(f'a device or build tool was called in the dry run: {handle.read()}')
        return result

    def owner_lines(self, result, platform):
        """The lines that the owner reads: `<platform>: …` on stdout."""
        return [line for line in result.stdout.splitlines() if line.startswith(f'{platform}: ')]

    def assert_platform(self, result, platform, facts, smoke, final):
        want = [f'{platform}: {fact} {outcome}' for fact, outcome in facts]
        want.append(f'{platform}: smoke {smoke}')
        want.append(final)
        self.assertEqual(self.owner_lines(result, platform), want, result.stdout + result.stderr)

    def test_all_facts_pass(self):
        result = self.run_spike('pass', 'ios')
        self.assert_platform(result, 'ios', [(f, 'ok') for f in FACTS], 'ok',
                             f'ios: ota-spike {EXPECTED_ALL} checks ok, 0 failed')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_steps_as_written_in_task_2_are_not_written(self):
        result = self.run_spike('stub', 'android')
        facts = [('N1', 'FAIL: not written (Task 3)'), ('N2', 'FAIL: not written (Task 4)'),
                 ('N3 throws', 'FAIL: not written (Task 5)'), ('N3 again', 'FAIL: not written (Task 5)'),
                 ('N3 killed', 'FAIL: not written (Task 5)'), ('N6', 'FAIL: not written (Task 6)')]
        # Each stub: its FAIL line and the count check; the whole-run count.
        self.assert_platform(result, 'android', facts, 'ok', 'android: ota-spike 11 checks ok, 13 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_failed_check_names_the_check(self):
        result = self.run_spike('fail', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[1], 'ios: N2 FAIL: line /^\\[fixture-ota\\] fetch fetched id=/')
        self.assertEqual([l for l in lines if l.endswith(' ok')], [f'ios: {f} ok' for f in FACTS if f != 'N2'] + ['ios: smoke ok'])
        self.assertEqual(lines[-1], f'ios: ota-spike {EXPECTED_ALL - 1} checks ok, 1 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_another_number_of_checks_fails(self):
        result = self.run_spike('count', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[5], 'ios: N6 FAIL: the step evaluated 3 checks, want 4')
        self.assertEqual(lines[-1], f'ios: ota-spike {EXPECTED_ALL - 1} checks ok, 2 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_step_that_ran_no_check_fails(self):
        result = self.run_spike('none', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[3], 'ios: N3 again FAIL: the step evaluated 0 checks, want 3')
        self.assertNotEqual(result.returncode, 0)

    def test_a_stopped_run_leaves_the_later_facts_not_reached(self):
        result = self.run_spike('stopped', 'ios')
        facts = [('N1', 'ok'), ('N2', 'ok'),
                 ('N3 throws', 'FAIL: the device log does not have the end marker of N3 throws; the run stops')]
        facts += [(f, 'FAIL: not reached: the run stopped at N3 throws') for f in ['N3 again', 'N3 killed', 'N6']]
        # N3 throws: its FAIL line and the count check; 3 facts not reached; the whole-run count.
        self.assert_platform(result, 'ios', facts, 'ok', 'ios: ota-spike 21 checks ok, 6 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_missing_tool_reaches_no_fact(self):
        result = self.run_spike('no-tool', 'android')
        reason = 'Maestro not found (on PATH or in ~/.maestro/bin)'
        self.assertEqual(self.owner_lines(result, 'android'),
                         [f'android: setup FAIL: {reason}']
                         + [f'android: {f} FAIL: not reached: setup failed' for f in FACTS]
                         + ['android: smoke FAIL: not reached: setup failed',
                            'android: ota-spike 0 checks ok, 8 failed'])
        self.assertNotEqual(result.returncode, 0)

    def test_a_device_that_is_not_booted_reaches_no_fact(self):
        result = self.run_spike('no-device', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[0], "ios: setup FAIL: no booted simulator 'iPhone 17 Pro Max' (dry run)")
        self.assertEqual(lines[1:7], [f'ios: {f} FAIL: not reached: setup failed' for f in FACTS])
        # The checks before the device ran (build, bundles, copy, server).
        self.assertEqual(lines[-1], 'ios: ota-spike 9 checks ok, 8 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_failed_smoke_run_fails(self):
        result = self.run_spike('smoke-fail', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[6], 'ios: smoke FAIL: run.sh ios smoke exited 1: ios: 9 checks ok, 1 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_two_platforms_run_one_after_the_other(self):
        result = self.run_spike('pass', 'ios', 'android')
        self.assertEqual(self.owner_lines(result, 'ios')[-1], f'ios: ota-spike {EXPECTED_ALL} checks ok, 0 failed')
        self.assertEqual(self.owner_lines(result, 'android')[-1], f'android: ota-spike {EXPECTED_ALL} checks ok, 0 failed')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        result = self.run_spike('no-tool', 'ios', 'android')
        self.assertEqual(self.owner_lines(result, 'ios')[-1], 'ios: ota-spike 0 checks ok, 8 failed')
        self.assertEqual(self.owner_lines(result, 'android')[-1], 'android: ota-spike 0 checks ok, 8 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_bad_argument_is_the_usage(self):
        for args in [(), ('web',), ('ios', 'ios')]:
            with self.subTest(args):
                result = self.run_spike('pass', *args)
                self.assertEqual(result.returncode, 2)
                self.assertIn('usage: e2e-native/ota-spike.sh <ios|android>...', result.stderr)


if __name__ == '__main__':
    unittest.main()
