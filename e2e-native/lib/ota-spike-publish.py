#!/usr/bin/env python3
"""ota-spike-publish.py [--bytecode <m>] <native build directory> <server root>

Writes the update of a native build directory (the output of `ferrobase build-native --fingerprint`) for the
spike server (spike/scripts/update-server.py), and prints its update id:

    <server root>/hbc-<n>/<platform>/<fingerprint>/manifest.json
    <server root>/hbc-<n>/<platform>/<fingerprint>/assets/<hash>      one for each file

<n> is the bytecode version of native.json. The manifest is the manifest of design 5c, section 7: compact JSON,
the launch file with the path main.jsbundle, the other files sorted by the bytes of the path, createdAt
1970-01-01T00:00:00.000Z, and the id of section 6 (the code of tools/ota-update-id.py). A publish replaces the
update of the same (bytecode version, platform, fingerprint). Each file must have the SHA-256 that native.json
gives.

  --bytecode <m>   writes <m> as the little-endian u32 at byte 8 of the copy of the launch file (the bytecode
                   version of a Hermes file), and keeps metadata.bytecodeVersion at the value of native.json. The
                   hash and the id are of the changed copy. The build directory does not change.

A test tool of e2e-native/ota-spike.sh; the server of the product is `ferrobase serve`.
"""
import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
CREATED_AT = '1970-01-01T00:00:00.000Z'
LAUNCH_PATH = 'main.jsbundle'
FORMAT = 1


def id_tool():
    # No __pycache__ in tools/ of the worktree.
    sys.dont_write_bytecode = True
    path = os.path.join(REPO, 'tools', 'ota-update-id.py')
    spec = importlib.util.spec_from_file_location('ota_update_id', path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class PublishError(Exception):
    pass


def read_native(directory):
    with open(os.path.join(directory, 'native.json'), encoding='utf-8') as handle:
        native = json.load(handle)
    if not native.get('fingerprint'):
        raise PublishError('the bundle has no fingerprint: build it with --fingerprint')
    if native.get('bytecodeVersion') is None:
        raise PublishError('the bundle is plain JavaScript: it has no bytecode version for the path hbc-<n>')
    return native


def read_file(directory, path, entry):
    with open(os.path.join(directory, path), 'rb') as handle:
        data = handle.read()
    if hashlib.sha256(data).hexdigest() != entry['sha256']:
        raise PublishError(f'{path} is not the file that native.json lists (another SHA-256)')
    return data


def build_update(directory, bytecode):
    """The manifest bytes, the id and the files (hash to bytes) of the update."""
    tool = id_tool()
    native = read_native(directory)
    files = native['files']
    launch = native['launch']
    launch_data = read_file(directory, launch, files[launch])
    if bytecode is not None:
        if len(launch_data) < 12:
            raise PublishError(f'{launch} has fewer than 12 bytes')
        launch_data = launch_data[:8] + bytecode.to_bytes(4, 'little') + launch_data[12:]
    blobs = {}

    def asset(path, data):
        hash_ = tool.asset_hash(hashlib.sha256(data).hexdigest())
        blobs[hash_] = data
        return {'hash': hash_, 'url': f'assets/{hash_}', 'path': path}

    launch_asset = asset(LAUNCH_PATH, launch_data)
    paths = sorted((path for path in files if path != launch), key=lambda path: path.encode('utf-8'))
    assets = [asset(path, read_file(directory, path, files[path])) for path in paths]
    update_id = tool.update_id(native['fingerprint'], launch_asset['hash'], [(a['path'], a['hash']) for a in assets])
    manifest = {
        'id': update_id,
        'createdAt': CREATED_AT,
        'runtimeVersion': native['fingerprint'],
        'launchAsset': launch_asset,
        'assets': assets,
        'metadata': {'bundleId': native['bundleId'], 'bytecodeVersion': native['bytecodeVersion'], 'format': FORMAT},
    }
    text = json.dumps(manifest, separators=(',', ':'), ensure_ascii=False).encode('utf-8')
    pair = os.path.join(f"hbc-{native['bytecodeVersion']}", native['platform'], native['fingerprint'])
    return pair, update_id, text, blobs


def publish(directory, root, bytecode):
    pair, update_id, text, blobs = build_update(directory, bytecode)
    target = os.path.join(root, pair)
    parent = os.path.dirname(target)
    os.makedirs(parent, exist_ok=True)
    # The new update is written beside the old one and then takes its name: a request sees one or the other
    # (or, for the instant between the two renames, no directory: a 426).
    work = tempfile.mkdtemp(prefix='.publish-', dir=parent)
    try:
        os.makedirs(os.path.join(work, 'assets'))
        for hash_, data in blobs.items():
            with open(os.path.join(work, 'assets', hash_), 'wb') as handle:
                handle.write(data)
        with open(os.path.join(work, 'manifest.json'), 'wb') as handle:
            handle.write(text)
        os.chmod(work, 0o755)
        old = None
        if os.path.exists(target):
            old = tempfile.mkdtemp(prefix='.old-', dir=parent)
            os.rmdir(old)
            os.rename(target, old)
        os.rename(work, target)
        if old:
            shutil.rmtree(old)
    except BaseException:
        shutil.rmtree(work, ignore_errors=True)
        raise
    return update_id


def u32(text):
    value = int(text)
    if not 0 <= value <= 0xFFFFFFFF:
        raise argparse.ArgumentTypeError(f'{text} is not a u32')
    return value


def main(argv):
    parser = argparse.ArgumentParser(
        prog='ota-spike-publish.py', usage='ota-spike-publish.py [--bytecode <m>] <native build directory> <server root>',
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--bytecode', type=u32, metavar='<m>')
    parser.add_argument('directory')
    parser.add_argument('root')
    args = parser.parse_args(argv)
    try:
        print(publish(args.directory, args.root, args.bytecode))
    except (OSError, ValueError, KeyError, PublishError) as error:
        print(f'error: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
