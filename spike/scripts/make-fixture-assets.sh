#!/bin/sh
# Makes the fixture's image (a 64x64 teal PNG). Images are not kept in git.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$ROOT/fixture/assets"
python3 - "$ROOT/fixture/assets/logo.png" <<'PY'
import struct, sys, zlib
width = height = 64
raw = b''.join(b'\x00' + bytes([11, 79, 74, 255]) * width for _ in range(height))
def chunk(kind, data):
    return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data) & 0xffffffff)
png = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open(sys.argv[1], 'wb').write(png)
PY
echo "wrote fixture/assets/logo.png"
