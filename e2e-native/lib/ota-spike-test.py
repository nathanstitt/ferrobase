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
import shlex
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
# The second server of the extra device proofs (lib/ota-spike-aux.py): a refusal whose body never ends, and the
# files of the spike server's root with a barrier on one path.

AUX = os.path.join(HERE, 'ota-spike-aux.py')


def wait_line(path, pattern, pid):
    """The line number of the first line of a log file that matches, after an event wait (lib/assert-log.py)."""
    result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'wait', path, '0', pattern, str(pid)],
                            capture_output=True, text=True)
    if result.returncode != 0:
        raise AssertionError(f'no line /{pattern}/ in {path}: {result.stderr}')
    return int(result.stdout)


class AuxServer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.work = tempfile.mkdtemp(prefix='ota-aux-test-')
        cls.root = os.path.join(cls.work, 'root')
        cls.barrier = '/hbc-99/ios/' + FINGERPRINT + '/assets/' + 'B' * 43
        os.makedirs(os.path.join(cls.root, cls.barrier.lstrip('/').rsplit('/', 1)[0]))
        with open(os.path.join(cls.root, cls.barrier.lstrip('/')), 'wb') as handle:
            handle.write(b'barrier bytes')
        with open(os.path.join(cls.root, 'plain.txt'), 'wb') as handle:
            handle.write(b'plain')
        cls.log = os.path.join(cls.work, 'aux.log')
        open(cls.log, 'w').close()
        cls.port = free_port()
        cls.server = subprocess.Popen(
            [sys.executable, '-I', AUX, '--root', cls.root, '--port', str(cls.port), '--log', cls.log,
             '--barrier', cls.barrier, '--barrier-count', '2'], stderr=subprocess.PIPE, text=True)
        line = cls.server.stderr.readline()
        if not line.startswith('ota-spike-aux: '):
            cls.server.kill()
            raise RuntimeError(f'the aux server did not start: {line!r}')

    @classmethod
    def tearDownClass(cls):
        cls.server.terminate()
        cls.server.wait()
        cls.server.stderr.close()
        shutil.rmtree(cls.work)

    def get(self, path):
        connection = http.client.HTTPConnection('127.0.0.1', self.port)
        try:
            connection.request('GET', path)
            answer = connection.getresponse()
            return answer.status, answer.read()
        finally:
            connection.close()

    def test_the_endless_refusal_has_a_body_that_does_not_end(self):
        path = f'/endless/hbc-99/ios/{FINGERPRINT}/manifest.json'
        connection = http.client.HTTPConnection('127.0.0.1', self.port)
        connection.request('GET', path)
        answer = connection.getresponse()
        self.assertEqual((answer.status, answer.getheader('Content-Type')), (426, 'application/json'))
        data = answer.read(1_000_000)
        self.assertEqual(len(data), 1_000_000)
        self.assertEqual(data[:2], b'xy')
        self.assertEqual(data[2:2 + 3 * 1364], '€'.encode() * 1364)
        connection.close()
        wait_line(self.log, rf' GET {re.escape(path)} 426 closed sent=\d+$', self.server.pid)
        with open(self.log, encoding='utf-8') as handle:
            text = handle.read()
        self.assertIn(f' GET {path} 426 begin\n', text)

    def test_the_expected_body_is_the_first_4096_bytes_cut_at_a_character(self):
        result = subprocess.run([sys.executable, '-I', AUX, '--expected-body'], capture_output=True)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, ('xy' + '€' * 1364).encode())
        self.assertEqual(len(result.stdout), 4094)

    def test_the_barrier_holds_each_request_until_the_count(self):
        import threading
        answers = []

        def fetch():
            answers.append(self.get(self.barrier))

        first = threading.Thread(target=fetch)
        first.start()
        wait_line(self.log, rf'barrier {re.escape(self.barrier)} waiting 1$', self.server.pid)
        with open(self.log, encoding='utf-8') as handle:
            self.assertNotIn(f' GET {self.barrier} 200 ', handle.read())
        second = threading.Thread(target=fetch)
        second.start()
        first.join()
        second.join()
        self.assertEqual(answers, [(200, b'barrier bytes')] * 2)
        with open(self.log, encoding='utf-8') as handle:
            text = handle.read()
        self.assertEqual(text.count(f' GET {self.barrier} 200 13 '), 2)
        self.assertIn(f'barrier {self.barrier} released after 2 requests\n', text)

    def test_other_paths_are_the_files_of_the_root(self):
        self.assertEqual(self.get('/plain.txt'), (200, b'plain'))
        self.assertEqual(self.get('/absent'), (404, b''))
        self.assertEqual(self.get('/a/../plain.txt'), (400, b''))


# ---------------------------------------------------------------------------------------------------------------
# The checks of lib/assert-log.py that the steps of the OTA spikes add (last, refusal-json, refusal-body, the stop
# pattern of wait).

ASSERT_LOG = os.path.join(HERE, 'assert-log.py')
REFUSAL_PREFIX = '[fixture-ota] error code=E_UPDATES_REFUSED message='


def refusal_line(status, body):
    return REFUSAL_PREFIX + json.dumps({'status': status, 'body': body}, separators=(',', ':'), ensure_ascii=False)


class AssertLogChecks(unittest.TestCase):
    def setUp(self):
        self.work = tempfile.mkdtemp(prefix='ota-assert-')

    def tearDown(self):
        shutil.rmtree(self.work)

    def write(self, name, lines):
        path = os.path.join(self.work, name)
        with open(path, 'w', encoding='utf-8') as handle:
            handle.writelines(line + '\n' for line in lines)
        return path

    def check(self, lines, *checks):
        result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'check', 'step', self.write('w.log', lines), *checks],
                                capture_output=True, text=True)
        return result.returncode, result.stdout

    def test_last_reads_the_last_selected_line(self):
        lines = ['[fixture] start updateId=a embedded=false label=A', 'x', '[fixture] start updateId=e embedded=true label=undefined']
        self.assertEqual(self.check(lines, 'last:^\\[fixture\\] start ::updateId=e embedded=true ')[0], 0)
        code, out = self.check(lines, 'last:^\\[fixture\\] start ::label=A$')
        self.assertEqual(code, 3)
        self.assertIn('FAIL step: the last line /^\\[fixture\\] start / matches /label=A$/', out)
        # No selected line is a failed check (the step did not run).
        self.assertEqual(self.check(['x'], 'last:^\\[fixture\\] start ::label')[0], 3)

    def test_refusal_json_parses_the_message_and_the_body(self):
        body = json.dumps({'error': 'update-app', 'bytecodeVersion': '99'})
        self.assertEqual(self.check([refusal_line(426, body)], 'refusal-json:426:error=update-app')[0], 0)
        for name, lines in [('other word', [refusal_line(426, json.dumps({'error': 'update_app'}))]),
                            ('other status', [refusal_line(404, body)]),
                            ('body not JSON', [refusal_line(426, 'not json')]),
                            ('message not JSON', [REFUSAL_PREFIX + '{"status":426,"body":']),
                            ('two lines', [refusal_line(426, body)] * 2),
                            ('no line', ['x'])]:
            with self.subTest(name):
                code, out = self.check(lines, 'refusal-json:426:error=update-app')
                self.assertEqual(code, 3, out)

    def test_refusal_body_compares_with_a_file(self):
        expected = os.path.join(self.work, 'body.txt')
        text = 'xy' + '€' * 1364
        with open(expected, 'w', encoding='utf-8') as handle:
            handle.write(text)
        self.assertEqual(self.check([refusal_line(426, text)], f'refusal-body:426:{expected}')[0], 0)
        code, out = self.check([refusal_line(426, text + '€')], f'refusal-body:426:{expected}')
        self.assertEqual(code, 3)
        self.assertIn('4097 bytes', out)

    def test_a_long_refusal_is_read_from_its_parts(self):
        # The device logs cut a long line (os_log near 1 KB, logcat near 4 KB): the app writes a long message in parts.
        expected = os.path.join(self.work, 'body.txt')
        text = 'xy' + '€' * 1364
        with open(expected, 'w', encoding='utf-8') as handle:
            handle.write(text)
        message = json.dumps({'status': 426, 'body': text}, separators=(',', ':'), ensure_ascii=False)
        parts = [message[i:i + 600] for i in range(0, len(message), 600)]
        lines = [f'[fixture-ota] error code=E_UPDATES_REFUSED parts={len(parts)}']
        lines += [f'[fixture-ota] error-part {n} {part}' for n, part in enumerate(parts, 1)]
        self.assertEqual(self.check(lines, f'refusal-body:426:{expected}')[0], 0)
        self.assertEqual(self.check(lines[:-1], f'refusal-body:426:{expected}')[0], 3)
        swapped = lines[:1] + [lines[2], lines[1]] + lines[3:]
        self.assertEqual(self.check(swapped, f'refusal-body:426:{expected}')[0], 3)

    def test_error_reads_the_message_inline_or_in_parts(self):
        inline = ['[fixture-ota] error code=E_UPDATES_BAD_UPDATE message={"id":"t1","reason":"r"}']
        parted = ['[fixture-ota] error code=E_UPDATES_BAD_UPDATE parts=2', '[fixture-ota] error-part 1 {"id":"t1",',
                  '[fixture-ota] error-part 2 "reason":"r"}']
        for lines in (inline, parted):
            self.assertEqual(self.check(lines, 'error:E_UPDATES_BAD_UPDATE:^\\{"id":"t1",.*\\}$')[0], 0)
            self.assertEqual(self.check(lines, 'error:E_UPDATES_BAD_UPDATE:^\\{"id":"t2"')[0], 3)
            self.assertEqual(self.check(lines, 'error:E_UPDATES_REFUSED:.')[0], 3)

    def test_oslog_decode_gives_the_bytes_that_the_app_wrote(self):
        # `log show` writes a backslash as \134 (and other bytes as octal escapes); the app wrote the JSON text.
        source = os.path.join(self.work, 'show.txt')
        with open(source, 'wb') as handle:
            handle.write(b'2026 Fixture[1:2] [fixture-ota] message={"body":"{\\134"error\\134": 1} \\342\\202\\254 \xe2\x82\xac"}\n')
        out = os.path.join(self.work, 'decoded.txt')
        result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'oslog-decode', source, out], capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        with open(out, 'rb') as handle:
            self.assertEqual(handle.read(),
                             '2026 Fixture[1:2] [fixture-ota] message={"body":"{\\"error\\": 1} € €"}\n'.encode())

    def test_wait_ends_on_the_stop_pattern(self):
        path = self.write('live.log', ['[fixture-ota] end'])
        sleeper = subprocess.Popen(['/bin/sh', '-c', 'read line'], stdin=subprocess.PIPE)
        try:
            result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'wait', path, '0', r'\[fixture\] hang',
                                     str(sleeper.pid), r'\[fixture-ota\] end'], capture_output=True, text=True)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn('matched the stop pattern', result.stderr)
            path = self.write('live2.log', ['[fixture] hang', '[fixture-ota] end'])
            result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'wait', path, '0', r'\[fixture\] hang',
                                     str(sleeper.pid), r'\[fixture-ota\] end'], capture_output=True, text=True)
            self.assertEqual((result.returncode, result.stdout), (0, '1\n'))
        finally:
            sleeper.communicate(b'\n')


# ---------------------------------------------------------------------------------------------------------------
# The waits on the live device log (lib/ios.sh and lib/android.sh, used by the step N3 killed). Each wait ends on an
# event: a line of the device, the end of the reader, or else the hang guard, which names what did not come. The
# reader is a process that runs on (a stand-in for `log stream` or `adb logcat`); the file is what it wrote.

IOS_APP_EXIT = ('2026-12-09 18:47:05.079 Df launchd_sim[54226:262bb67] [user/501/UIKitApplication:org.ferrobase.e2e.'
                'fixture[3e72][rb-legacy] [{pid}]:] exited due to SIGSEGV | sent by exc handler[{pid}], ran for 780ms')
ANDROID_APP_EXIT = 'I/ActivityManager(  612): Process org.ferrobase.e2e.fixture (pid {pid}) has died: fg  TOP'
# The stop pattern of the hang wait of ota-spike.sh (n3_killed), with the platform's end of the app's process.
HANG = r'^.*\[fixture\] hang$'
HANG_STOP = r'\[fixture-ota\] end$|FATAL|'
q = shlex.quote


class LiveLogWaits(unittest.TestCase):
    def setUp(self):
        self.work = tempfile.mkdtemp(prefix='ota-live-')
        # The reader of the live log: a process that runs until the test ends it.
        self.reader = subprocess.Popen(['/bin/sh', '-c', 'read line'], stdin=subprocess.PIPE)

    def tearDown(self):
        self.reader.communicate(b'\n')
        shutil.rmtree(self.work)

    def write(self, name, lines):
        path = os.path.join(self.work, name)
        with open(path, 'w', encoding='utf-8') as handle:
            handle.writelines(line + '\n' for line in lines)
        return path

    def lib(self, platform, script):
        """Runs <script> in bash after lib/<platform>.sh, with the reader's pid in READER and a guard of 1 s. The
        script replaces each device function that it calls; xcrun and adb are not called."""
        prelude = (f'HERE={q(E2E)}; APP_ID=org.ferrobase.e2e.fixture; HANG_GUARD=1; READER={self.reader.pid}\n'
                   f'source {q(os.path.join(HERE, platform + ".sh"))}\n')
        result = subprocess.run(['/bin/bash', '-c', prelude + script], capture_output=True, text=True, cwd=self.work)
        self.assertEqual(result.stderr, '')
        return result.stdout

    def test_the_guard_ends_a_wait_that_has_no_event(self):
        path = self.write('live.log', ['Filtering the log data using "composedMessage CONTAINS ..."'])
        result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'wait', path, '0', 'e2e-runner wait 0a1b',
                                 str(self.reader.pid), '--guard=1'], capture_output=True, text=True)
        self.assertEqual(result.returncode, 4, result.stderr)
        self.assertIn('hang guard', result.stderr)
        self.assertIn('/e2e-runner wait 0a1b/', result.stderr)
        # A line that comes ends the wait before the guard.
        path = self.write('live2.log', ['x', 'e2e-runner wait 0a1b'])
        result = subprocess.run([sys.executable, '-I', ASSERT_LOG, 'wait', path, '0', 'e2e-runner wait 0a1b',
                                 str(self.reader.pid), '--guard=1'], capture_output=True, text=True)
        self.assertEqual((result.returncode, result.stdout), (0, '2\n'))

    def test_an_ios_reader_that_loses_its_marker_fails_and_names_it(self):
        # The device takes the marker, but the stream never writes it: the attach fails with the marker's name.
        out = self.lib('ios', 'f=live.log; echo "Filtering the log data using x" > "$f"; LOG_WAIT_PID=$READER\n'
                              'runner_log() { :; }\n'
                              'status=0; log_wait_attached "$f" || status=$?; echo "status=$status"; cat "$f.wait-err"\n')
        self.assertRegex(out, r'^status=4\nhang guard: no line matched /e2e-runner wait [0-9a-f]{8}/ in 1 s')

    def test_the_end_of_the_app_ends_the_hang_wait_on_ios(self):
        # H ends with no line of its own (a crash): the line of launchd_sim for the launched pid ends the wait. The
        # end of another process of the app (an earlier start) and the lines before the marker do not.
        out = self.lib('ios', f'''
xcrun() {{ echo "org.ferrobase.e2e.fixture: 12357"; }}
app_launch
f=live.log
printf '%s\\n' {q(IOS_APP_EXIT.format(pid=12000))} 'e2e-runner wait 0a1b0a1b' {q(IOS_APP_EXIT.format(pid=12001))} \\
    {q(IOS_APP_EXIT.format(pid=12357))} > "$f"
LOG_WAIT_PID=$READER; LOG_WAIT_AFTER=2
status=0; log_wait_line "$f" {q(HANG)} {q(HANG_STOP)}"$(app_ended_pattern)" || status=$?
echo "pid=$APP_LAUNCHED_PID status=$status"; cat "$f.wait-err"
''')
        self.assertRegex(out, r'^pid=12357 status=2\na line matched the stop pattern .*\[12357\]:\] exited due to SIGSEGV')

    def test_the_end_of_the_app_ends_the_hang_wait_on_android(self):
        out = self.lib('android', f'''
f=live.log
printf '%s\\n' 'I/ReactNativeJS( 4242): e2e-runner wait 0a1b0a1b' {q(ANDROID_APP_EXIT.format(pid=4242))} > "$f"
LOG_WAIT_PID=$READER; LOG_WAIT_AFTER=1
status=0; log_wait_line "$f" {q(HANG)} {q(HANG_STOP)}"$(app_ended_pattern)" || status=$?
echo "status=$status"; cat "$f.wait-err"
''')
        self.assertRegex(out, r'^status=2\na line matched the stop pattern .*\(pid 4242\) has died')

    def test_the_hang_line_ends_the_wait_before_the_end_of_the_app(self):
        out = self.lib('android', f'''
f=live.log
printf '%s\\n' 'I/ReactNativeJS( 4242): e2e-runner wait 0a1b0a1b' 'E/ReactNativeJS( 4242): [fixture] hang' \\
    {q(ANDROID_APP_EXIT.format(pid=4242))} > "$f"
LOG_WAIT_PID=$READER; LOG_WAIT_AFTER=1
status=0; log_wait_line "$f" {q(HANG)} {q(HANG_STOP)}"$(app_ended_pattern)" || status=$?
echo "status=$status"
''')
        self.assertEqual(out, 'status=0\n')


# ---------------------------------------------------------------------------------------------------------------
# The lock of e2e-native/fixture/node_modules (lib/fixture-lock.sh): build-binaries.sh changes the tree in place and
# tools/ota-patch-check.sh reads it, so each refuses to start while the other one runs. The holder here is a live
# process with the owner line of the other tool. The build tools are stand-ins that fail at once, so a tool that
# does not refuse ends with another error, not with a build.

PATCH_CHECK = os.path.join(REPO, 'tools', 'ota-patch-check.sh')
BUILD_BINARIES = os.path.join(E2E, 'build-binaries.sh')


class FixtureLock(unittest.TestCase):
    def setUp(self):
        self.work = tempfile.mkdtemp(prefix='ota-lock-')
        self.lock = os.path.join(self.work, 'fixture-node-modules.lock')
        self.holder = subprocess.Popen(['/bin/sh', '-c', 'read line'], stdin=subprocess.PIPE)
        self.bin = os.path.join(self.work, 'bin')
        os.mkdir(self.bin)
        for tool in ['cargo', 'pnpm', 'xcodebuild', 'pod', 'gradle', 'swiftc', 'java', 'kotlinc']:
            path = os.path.join(self.bin, tool)
            with open(path, 'w') as handle:
                handle.write('#!/bin/sh\necho "stand-in: $0 was called" >&2\nexit 97\n')
            os.chmod(path, 0o755)

    def tearDown(self):
        self.holder.communicate(b'\n')
        shutil.rmtree(self.work)

    def hold(self, what):
        os.mkdir(self.lock)
        with open(os.path.join(self.lock, 'owner'), 'w') as handle:
            handle.write(f'{self.holder.pid} {what}\n')

    def run_tool(self, *command):
        env = dict(os.environ, FIXTURE_LOCK=self.lock, PATH=self.bin + ':/usr/bin:/bin')
        return subprocess.run(list(command), capture_output=True, text=True, env=env)

    def test_the_patch_check_refuses_while_a_build_holds_the_lock(self):
        self.hold('e2e-native/build-binaries.sh ios')
        result = self.run_tool('/bin/sh', PATCH_CHECK)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f'error: e2e-native/build-binaries.sh ios (pid {self.holder.pid}) uses '
                      'e2e-native/fixture/node_modules now', result.stderr)
        # The lock stays the holder's.
        with open(os.path.join(self.lock, 'owner')) as handle:
            self.assertEqual(handle.read(), f'{self.holder.pid} e2e-native/build-binaries.sh ios\n')

    def test_build_binaries_refuses_while_the_check_holds_the_lock(self):
        self.hold('tools/ota-patch-check.sh')
        result = self.run_tool('/bin/bash', BUILD_BINARIES, 'ios')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f'error: tools/ota-patch-check.sh (pid {self.holder.pid}) uses '
                      'e2e-native/fixture/node_modules now', result.stderr)
        self.assertNotIn('stand-in', result.stderr)

    def test_a_stale_lock_is_taken_over_and_released(self):
        dead = subprocess.Popen(['/usr/bin/true'])
        dead.wait()
        os.mkdir(self.lock)
        with open(os.path.join(self.lock, 'owner'), 'w') as handle:
            handle.write(f'{dead.pid} e2e-native/build-binaries.sh ios\n')
        lib = os.path.join(HERE, 'fixture-lock.sh')
        result = subprocess.run(['/bin/sh', '-c', f'. {q(lib)}; fixture_lock_take test && cat "$FIXTURE_LOCK/owner" '
                                 '&& fixture_lock_release && [ ! -e "$FIXTURE_LOCK" ] && echo released'],
                                capture_output=True, text=True, env=dict(os.environ, FIXTURE_LOCK=self.lock))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('is stale', result.stderr)
        self.assertRegex(result.stdout, r'^[0-9]+ test\nreleased\n$')


class BinaryRecord(unittest.TestCase):
    """lib/record.sh: the binary record runs no Python (review of Task 16, item 6)."""

    def setUp(self):
        self.work = tempfile.mkdtemp(prefix='ota-record-')
        self.bin = os.path.join(self.work, 'bin')
        os.mkdir(self.bin)
        for tool in ['python3', 'python']:
            path = os.path.join(self.bin, tool)
            with open(path, 'w') as handle:
                handle.write('#!/bin/sh\necho "stand-in: $0 was called" >&2\nexit 97\n')
            os.chmod(path, 0o755)
        self.out = os.path.join(self.work, 'out')
        os.mkdir(self.out)

    def tearDown(self):
        shutil.rmtree(self.work)

    def record(self, native):
        with open(os.path.join(self.out, 'native.json'), 'w') as handle:
            json.dump(native, handle)
        lib = os.path.join(HERE, 'record.sh')
        return subprocess.run(['/bin/bash', '-c', f'. {q(lib)}; binary_record ios 0123456789abcdef0123 {q(self.out)}'],
                              capture_output=True, text=True, env=dict(os.environ, PATH=self.bin + ':/usr/bin:/bin'))

    def test_the_ios_link_set_is_compact_and_sorted(self):
        result = self.record({'platform': 'ios', 'iosLinkSet': {'groups': ['media', 'maps', 'maps'], 'frameworks': ['b', 'A']}})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('stand-in', result.stderr)
        self.assertEqual(result.stdout, 'fingerprint 0123456789abcdef0123\n'
                                        'ios-link-set {"groups":["maps","media"],"frameworks":["A","b"]}\n')

    def test_a_bundle_with_no_link_set_fails(self):
        result = self.record({'platform': 'android'})
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertNotIn('stand-in', result.stderr)
        self.assertIn('has no iosLinkSet', result.stderr)
        self.assertNotIn('ios-link-set', result.stdout)

    def test_non_ascii_is_written_as_the_old_tool_wrote_it(self):
        """Review 17, item 8 (P15): each character after U+007F as a \\u escape (UTF-16), sorted by code point."""
        groups = ['é', 'e', '😀', 'ｚ', 'a\u007fb']
        result = self.record({'iosLinkSet': {'groups': groups, 'frameworks': []}})
        self.assertEqual(result.returncode, 0, result.stderr)
        expected = json.dumps({'groups': sorted(set(groups)), 'frameworks': []}, separators=(',', ':'))
        self.assertEqual(result.stdout, f'fingerprint 0123456789abcdef0123\nios-link-set {expected}\n')
        self.assertIn('\\u00e9', result.stdout)

    def test_a_link_set_that_is_not_two_lists_of_texts_fails(self):
        """Review 17, item 8 (P15): a number in a list, a text in place of a list, or a missing list."""
        for links in [{'groups': [1, 'a'], 'frameworks': []}, {'groups': 'all', 'frameworks': 'all'}, {'groups': ['a']},
                      {'groups': ['a'], 'frameworks': [None]}]:
            result = self.record({'iosLinkSet': links})
            self.assertNotEqual(result.returncode, 0, f'{links}: {result.stdout}')
            self.assertIn('iosLinkSet must have the lists groups and frameworks of texts', result.stderr, links)
            self.assertNotIn('ios-link-set', result.stdout)


# ---------------------------------------------------------------------------------------------------------------
# The dry run of ota-spike.sh.

FACTS = ['N1', 'N2', 'N3 throws', 'N3 again', 'N3 killed', 'N6', 'rollback', 'two fetches', 'long refusal']
EXPECTED_ALL = 56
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

    def test_the_steps_fail_each_fact_with_an_app_that_writes_no_line(self):
        # The steps as written, against the dry device (its log has only the runner's markers): no fact passes.
        result = self.run_spike('silent', 'android')
        lines = self.owner_lines(result, 'android')
        self.assertEqual([l.split(' FAIL')[0] for l in lines[:len(FACTS)]], [f'android: {f}' for f in FACTS],
                         result.stdout + result.stderr)
        self.assertTrue(all(' FAIL: ' in l for l in lines[:len(FACTS)]), lines)
        self.assertEqual(lines[len(FACTS)], 'android: smoke ok')
        self.assertRegex(lines[-1], r'^android: ota-spike \d+ checks ok, [1-9]\d* failed$')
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
        facts += [(f, 'FAIL: not reached: the run stopped at N3 throws') for f in FACTS[3:]]
        # 13 setup checks, N1, N2 and smoke pass. N3 throws: its FAIL line and the count check; 6 facts not reached;
        # the whole-run count.
        self.assert_platform(result, 'ios', facts, 'ok', 'ios: ota-spike 24 checks ok, 9 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_missing_tool_reaches_no_fact(self):
        result = self.run_spike('no-tool', 'android')
        reason = 'Maestro not found (on PATH or in ~/.maestro/bin)'
        self.assertEqual(self.owner_lines(result, 'android'),
                         [f'android: setup FAIL: {reason}']
                         + [f'android: {f} FAIL: not reached: setup failed' for f in FACTS]
                         + ['android: smoke FAIL: not reached: setup failed',
                            'android: ota-spike 0 checks ok, 11 failed'])
        self.assertNotEqual(result.returncode, 0)

    def test_a_device_that_is_not_booted_reaches_no_fact(self):
        result = self.run_spike('no-device', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[0], "ios: setup FAIL: no booted simulator 'iPhone 17 Pro Max' (dry run)")
        self.assertEqual(lines[1:1 + len(FACTS)], [f'ios: {f} FAIL: not reached: setup failed' for f in FACTS])
        # The checks before the device ran (build, bundles, copy, the two servers).
        self.assertEqual(lines[-1], 'ios: ota-spike 12 checks ok, 11 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_failed_smoke_run_fails(self):
        result = self.run_spike('smoke-fail', 'ios')
        lines = self.owner_lines(result, 'ios')
        self.assertEqual(lines[len(FACTS)], 'ios: smoke FAIL: run.sh ios smoke exited 1: ios: 9 checks ok, 1 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_two_platforms_run_one_after_the_other(self):
        result = self.run_spike('pass', 'ios', 'android')
        self.assertEqual(self.owner_lines(result, 'ios')[-1], f'ios: ota-spike {EXPECTED_ALL} checks ok, 0 failed')
        self.assertEqual(self.owner_lines(result, 'android')[-1], f'android: ota-spike {EXPECTED_ALL} checks ok, 0 failed')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        result = self.run_spike('no-tool', 'ios', 'android')
        self.assertEqual(self.owner_lines(result, 'ios')[-1], 'ios: ota-spike 0 checks ok, 11 failed')
        self.assertEqual(self.owner_lines(result, 'android')[-1], 'android: ota-spike 0 checks ok, 11 failed')
        self.assertNotEqual(result.returncode, 0)

    def test_a_bad_argument_is_the_usage(self):
        for args in [(), ('web',), ('ios', 'ios')]:
            with self.subTest(args):
                result = self.run_spike('pass', *args)
                self.assertEqual(result.returncode, 2)
                self.assertIn('usage: e2e-native/ota-spike.sh <ios|android>...', result.stderr)


if __name__ == '__main__':
    unittest.main()
