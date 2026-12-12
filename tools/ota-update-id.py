#!/usr/bin/env python3
"""Prints the update id of a native bundle (design 5c, section 6).

Usage:
    ota-update-id.py <native build directory>
        Reads native.json of the directory and prints the id of its update.
    ota-update-id.py --vector <runtimeVersion> <launchHash> [<path> <hash>]...
        Prints the id of the given values. A hash is base64url of 32 bytes with no padding.

The id is the first 32 hex characters (lower case) of SHA-256 over
"ferrobase-update-1\\n" <runtimeVersion> "\\n" <launchHash> "\\n" and, for each asset in the
given order, <path> "\\n" <hash> "\\n", as UTF-8. This tool is a test tool: the Rust crate
ferrobase-build and the launcher patch hold the production code.
"""

import base64
import hashlib
import json
import os
import sys

PREFIX = "ferrobase-update-1\n"


def update_id(runtime_version, launch_hash, assets):
    text = PREFIX + runtime_version + "\n" + launch_hash + "\n"
    for path, hash_ in assets:
        text += path + "\n" + hash_ + "\n"
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:32]


def asset_hash(sha256_hex):
    if len(sha256_hex) != 64:
        raise ValueError(f"the sha256 {sha256_hex!r} is not 64 hex characters")
    raw = bytes.fromhex(sha256_hex)
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def update_id_of_directory(directory):
    with open(os.path.join(directory, "native.json"), encoding="utf-8") as file:
        native = json.load(file)
    fingerprint = native.get("fingerprint")
    if not fingerprint:
        raise ValueError("the bundle has no fingerprint: build it with --fingerprint")
    files = native["files"]
    launch = native["launch"]
    # The field rule of design 5c, section 6: no control character, so the id text names one list of fields.
    for text in [fingerprint, *files]:
        if any(ord(c) < 0x20 or ord(c) == 0x7F for c in text):
            raise ValueError(f"{text!r} has a control character")
    launch_hash = asset_hash(files[launch]["sha256"])
    paths = sorted((path for path in files if path != launch), key=lambda path: path.encode("utf-8"))
    assets = [(path, asset_hash(files[path]["sha256"])) for path in paths]
    return update_id(fingerprint, launch_hash, assets)


def main(argv):
    if len(argv) >= 3 and argv[0] == "--vector" and len(argv) % 2 == 1:
        pairs = argv[3:]
        assets = [(pairs[i], pairs[i + 1]) for i in range(0, len(pairs), 2)]
        print(update_id(argv[1], argv[2], assets))
        return 0
    if len(argv) == 1 and not argv[0].startswith("--"):
        try:
            print(update_id_of_directory(argv[0]))
        except (OSError, ValueError, KeyError) as error:
            print(f"error: {error}", file=sys.stderr)
            return 1
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
