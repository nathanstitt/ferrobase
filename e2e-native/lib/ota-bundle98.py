#!/usr/bin/env python3
"""ota-bundle98.py — the bundle V of the flow `ota` of e2e-native/run.sh (plan 5c, Task 20).

  ota-bundle98.py <in directory> <out directory>
      Copies a `ferrobase build-native` output to <out directory> (which must not exist), writes 98 as the
      little-endian u32 at byte 8 of `bundle.hbc` (the bytecode version of a Hermes file), and writes `native.json`
      again with the new size and SHA-256 of `bundle.hbc`. `bytecodeVersion` of `native.json` stays as it is (99): the
      store does not read the header (plan decision 4), so the server offers the update, and the launcher must refuse
      the file before it stages it (design 5c, section 10, change 9).
  ota-bundle98.py --self-test
      Builds a 16-byte `bundle.hbc` with version 99 and its `native.json`, runs the copy, and checks the version 98,
      the new hash and size, the unchanged `bytecodeVersion`, and that the input is unchanged. Prints `self-test ok`.
"""
import hashlib
import json
import os
import shutil
import struct
import sys
import tempfile

LAUNCH = 'bundle.hbc'
VERSION_OFFSET = 8
NEW_VERSION = 98


def fail(text):
    print(f'error: {text}', file=sys.stderr)
    sys.exit(1)


def bump(source, target):
    """The copy of `source` in `target`, with bytecode version 98 in the launch file and its new hash."""
    if os.path.exists(target):
        fail(f'{target} exists')
    manifest_path = os.path.join(source, 'native.json')
    try:
        with open(manifest_path, encoding='utf-8') as handle:
            native = json.load(handle)
    except (OSError, ValueError) as error:
        fail(f'cannot read {manifest_path}: {error}')
    if native.get('launch') != LAUNCH or LAUNCH not in native.get('files', {}):
        fail(f'{manifest_path} does not list the launch file {LAUNCH}')
    shutil.copytree(source, target)
    launch = os.path.join(target, LAUNCH)
    with open(launch, 'rb') as handle:
        data = bytearray(handle.read())
    if len(data) < VERSION_OFFSET + 4:
        fail(f'{launch} has {len(data)} bytes: no bytecode version at byte {VERSION_OFFSET}')
    struct.pack_into('<I', data, VERSION_OFFSET, NEW_VERSION)
    with open(launch, 'wb') as handle:
        handle.write(data)
    native['files'][LAUNCH] = {'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
    with open(os.path.join(target, 'native.json'), 'w', encoding='utf-8') as handle:
        json.dump(native, handle, indent=2)
        handle.write('\n')


def self_test():
    with tempfile.TemporaryDirectory() as work:
        source = os.path.join(work, 'in')
        target = os.path.join(work, 'out')
        os.makedirs(os.path.join(source, 'assets'))
        header = bytes([0xc6, 0x1f, 0xbc, 0x03, 0xc1, 0x03, 0x19, 0x1f]) + struct.pack('<I', 99) + b'\x01\x02\x03\x04'
        assert len(header) == 16
        with open(os.path.join(source, LAUNCH), 'wb') as handle:
            handle.write(header)
        with open(os.path.join(source, 'assets', 'a.png'), 'wb') as handle:
            handle.write(b'png')
        native = {
            'bundleId': '0123456789abcdef0123',
            'bytecodeVersion': 99,
            'files': {
                'assets/a.png': {'bytes': 3, 'sha256': hashlib.sha256(b'png').hexdigest()},
                LAUNCH: {'bytes': 16, 'sha256': hashlib.sha256(header).hexdigest()},
            },
            'launch': LAUNCH,
        }
        with open(os.path.join(source, 'native.json'), 'w', encoding='utf-8') as handle:
            json.dump(native, handle, indent=2)
        bump(source, target)
        with open(os.path.join(target, LAUNCH), 'rb') as handle:
            data = handle.read()
        written = json.load(open(os.path.join(target, 'native.json'), encoding='utf-8'))
        checks = [
            (struct.unpack_from('<I', data, VERSION_OFFSET)[0] == NEW_VERSION, 'the u32 at byte 8 is 98'),
            (data[:8] == header[:8] and data[12:] == header[12:], 'the other bytes are unchanged'),
            (written['files'][LAUNCH]['sha256'] == hashlib.sha256(data).hexdigest(), 'native.json has the new hash'),
            (written['files'][LAUNCH]['sha256'] != native['files'][LAUNCH]['sha256'], 'the hash changed'),
            (written['files'][LAUNCH]['bytes'] == len(data) == 16, 'native.json has the size'),
            (written['bytecodeVersion'] == 99, 'bytecodeVersion stays 99'),
            (written['files']['assets/a.png'] == native['files']['assets/a.png'], 'the asset entry is unchanged'),
            (open(os.path.join(target, 'assets', 'a.png'), 'rb').read() == b'png', 'the asset is copied'),
            (open(os.path.join(source, LAUNCH), 'rb').read() == header, 'the input is unchanged'),
        ]
        for ok, text in checks:
            if not ok:
                fail(f'self-test: {text}: false')
    print('self-test ok')


def main():
    args = sys.argv[1:]
    if args == ['--self-test']:
        self_test()
    elif len(args) == 2:
        bump(*args)
    else:
        print(__doc__, file=sys.stderr)
        sys.exit(2)


if __name__ == '__main__':
    main()
